use super::*;
use crate::argparse::{ArgumentParser, Help, Kind, Namespace, Parsed};
use std::ffi::OsStr;

// eci_tuning.py: def main(argv=None)
fn parser(policy: &Path) -> ArgumentParser {
    let mut parser = ArgumentParser::new(
        "eci_tuning.py",
        Some(concat!(
            "Model tuning utilities for offline data and policy operations.\n\n",
            "Source checkout CLI: python3 -B -m eci_tuning --help\n",
            "The record contract is defined in eci_tuning.schema.json.\n"
        )),
    );
    parser.add_subparsers("command", true);
    for command in ["ingest", "validate", "rank", "recommend", "apply", "status"] {
        let p = parser.add_parser(command, None);
        p.add_argument(&["inputs"], Kind::ZeroOrMore).help =
            Help::Text("Named JSON, JSONL, or CSV files (no directory scans)".into());
        let hint = p.add_argument(&["--comparability"], Kind::Store);
        hint.choices = Some(CLASSES.into_iter().map(str::to_owned).collect());
        hint.help = Help::Text("Explicit protocol assertion; unknown by default".into());
        if matches!(command, "ingest" | "validate") {
            p.add_argument(&["--manifest"], Kind::Store).help =
                Help::Text("Refit run_manifest.json; diagnostic metadata only".into());
        }
        if command == "ingest" {
            p.add_argument(&["--output"], Kind::Store);
        }
        if command == "apply" {
            p.add_argument(&["--config"], Kind::Store).default = Some(crate::argparse::Value::Str(
                python_str::fsdecode(policy.as_os_str()),
            ));
            p.add_argument(&["--write"], Kind::StoreTrue).help =
                Help::Text("Explicitly write the displayed diff".into());
        }
    }
    parser
}

// eci_tuning.py: def main(argv=None)
fn attach_manifest(data: &mut Value, inputs: &[PathBuf], path: &Path) -> Result<()> {
    let manifest = load(path)?;
    validate_manifest(&manifest)?;
    let Value::Array(runs) = field_mut(data, "runs") else {
        unreachable!()
    };
    if runs.len() != 1 || inputs.len() != 1 {
        return Err(Error::validation(
            "manifest requires exactly one refit input and model",
        ));
    }
    let source = &inputs[0];
    let payload = load(source)?;
    if source
        .canonicalize()
        .map_err(|e| Error::io(e, source))?
        .parent()
        != path
            .canonicalize()
            .map_err(|e| Error::io(e, path))?
            .parent()
        || !payload.contains_key("results")
    {
        return Err(Error::validation(
            "manifest must accompany its sibling refit results",
        ));
    }
    let run = &mut runs[0];
    let id = get(&manifest, "run_id");
    if id != &Value::Null && id != at(run, "run_id") {
        return Err(Error::validation("manifest and result run_id conflict"));
    }
    let identities = get(&manifest, "local_identity_map");
    if identities.truthy() {
        let model = fast::values::pytext(at(run, "model"));
        let found = match identities {
            Value::Object(_) => identities.contains_key(model),
            Value::Array(items) => items.contains(at(run, "model")),
            Value::String(names) => names.contains(model),
            _ => {
                return Err(Error::new(
                    "TypeError",
                    format!(
                        "argument of type '{}' is not iterable",
                        type_name(identities)
                    ),
                ))
            }
        };
        if !found {
            return Err(Error::validation(
                "manifest and result model identity conflict",
            ));
        }
    }
    if at(run, "status") == &s("COMPUTED") && at(&manifest, "status") != &s("COMPUTED") {
        return Err(Error::validation("manifest and result status conflict"));
    }
    let diagnostic = get(&manifest, "diagnostic_status");
    let status = field_mut(field_mut(run, "diagnostics"), "status");
    if diagnostic != &Value::Null && status != &Value::Null && !equal(diagnostic, status) {
        return Err(Error::validation(
            "manifest and result diagnostics conflict",
        ));
    }
    if status == &Value::Null {
        *status = diagnostic.clone();
    }
    Ok(())
}

// eci_tuning.py: def main(argv=None)
fn execute(
    args: Namespace,
    now: impl FnOnce() -> Value,
    policy: &Path,
    root: &Path,
) -> Result<String> {
    let encode = |s: &json::PyStr| {
        python_str::fsencode_with_message(&posix_path::pure_text(s))
            .map(PathBuf::from)
            .map_err(|(_, message)| Error::new("UnicodeEncodeError", message))
    };
    let path = |key| {
        args.get(key)
            .and_then(crate::argparse::Value::as_pystr)
            .map(encode)
            .transpose()
    };
    let inputs = args["inputs"]
        .as_strings()
        .unwrap()
        .iter()
        .map(encode)
        .collect::<Result<Vec<_>>>()?;
    let paths = if inputs.is_empty() {
        &[catalog(root)][..]
    } else {
        inputs.as_slice()
    };
    const MAIN_FRAMES: usize = 4;
    if inputs.is_empty()
        && args["command"].as_str() == Some("status")
        && args["comparability"].as_str().is_none()
    {
        let configured = std::env::var_os("AGIW_ECI_TUNING_DATASET_DIR");
        let result = status_paths(
            None,
            configured.as_deref().map(Path::new),
            Some(policy),
            root,
            MAIN_FRAMES + 2,
        )?;
        ensure_finite(&result)?;
        return Ok(json::dumps(&result, INDENT) + "\n");
    }
    let mut data = ingest_at(
        paths,
        args["comparability"].as_str(),
        false,
        now,
        MAIN_FRAMES + 1,
    )?;
    if let Some(manifest) = path("manifest")? {
        attach_manifest(&mut data, &inputs, &manifest)?;
    }
    let count = |key| num(array(at(&data, key)).len());
    let result = match args["command"].as_str().unwrap() {
        "ingest" => data,
        "validate" => Value::object(vec![
            ("valid", Value::Bool(true)),
            ("runs", count("runs")),
            ("items", count("items")),
            ("fast_checks", count("fast_checks")),
            (
                "rejected_fast_checks",
                at(&data, "rejected_fast_checks").clone(),
            ),
        ]),
        "rank" => rank_at(&data, MAIN_FRAMES + 2)?,
        "recommend" => recommend_at(&data, MAIN_FRAMES + 2)?,
        "status" => status_paths(Some(&data), None, Some(policy), root, MAIN_FRAMES + 2)?,
        "apply" => {
            let target = path("config")?.unwrap();
            let write = args["write"].as_bool();
            let diff = apply_policy_with(&data, &target, write, |data| {
                recommend_at(data, MAIN_FRAMES + 2)
            })?;
            let change = if diff.is_empty() {
                "No policy changes."
            } else {
                &diff
            };
            let mode = if write {
                "Policy file written."
            } else {
                "Dry run; pass --write to apply."
            };
            return Ok(format!("{change}\n{mode}\nExternal runtime activation NOT_APPLIED; Nisi Mac configuration unchanged.\n"));
        }
        _ => unreachable!(),
    };
    ensure_finite(&result)?;
    let output = json::dumps(&result, INDENT) + "\n";
    if let Some(target) = path("output")? {
        std::fs::write(&target, output).map_err(|e| Error::io(e, &target))?;
        Ok(String::new())
    } else {
        Ok(output)
    }
}

// eci_tuning.py: def main(argv=None)
pub fn main_with(
    argv: &[impl AsRef<OsStr>],
    columns: Option<&str>,
    now: impl FnOnce() -> Value,
    policy: Option<&Path>,
    root: &Path,
) -> (u8, String, String) {
    match try_main_with(argv, columns, now, policy, root) {
        Ok(output) => output,
        Err(e) => {
            let class = if e.class == "Error" {
                "_csv.Error"
            } else {
                e.class
            };
            (1, String::new(), format!("{class}: {e}\n"))
        }
    }
}

// eci_tuning.py: def main(argv=None)
pub fn try_main_with(
    argv: &[impl AsRef<OsStr>],
    columns: Option<&str>,
    now: impl FnOnce() -> Value,
    policy: Option<&Path>,
    root: &Path,
) -> Result<(u8, String, String)> {
    let policy = match policy {
        Some(path) => expanduser(path)?,
        None => policy_path()?,
    };
    let args: Vec<_> = argv
        .iter()
        .map(|arg| python_str::fsdecode(arg.as_ref()))
        .collect();
    let args = match parser(&policy).parse_py_args(&args, columns) {
        Parsed::Exit {
            code,
            stdout,
            stderr,
        } => return Ok((code, stdout, stderr)),
        Parsed::Namespace(args) => args,
    };
    Ok(match execute(args, now, &policy, root) {
        Ok(output) => (0, output, String::new()),
        Err(e) if e.class == "NoRecommendation" => (2, String::new(), format!("{e}\n")),
        Err(e)
            if e.is_os_error()
                || matches!(
                    e.class,
                    "ValidationError"
                        | "JSONDecodeError"
                        | "UnicodeDecodeError"
                        | "ValueError"
                        | "TypeError"
                        | "KeyError"
                        | "RuntimeError"
                        | "RecursionError"
                        | "OverflowError"
                        | "ZeroDivisionError"
                ) =>
        {
            (
                2,
                String::new(),
                format!(
                    "ECI operation failed ({}); check inputs against eci_tuning.schema.json.\n",
                    e.class
                ),
            )
        }
        Err(e) => return Err(e),
    })
}

// eci_tuning.py: def main(argv=None)
pub fn main(
    argv: &[impl AsRef<OsStr>],
    columns: Option<&str>,
    root: &Path,
) -> (u8, String, String) {
    main_with(argv, columns, utc_now, None, root)
}
