use super::{
    class, hold_state_lock, show_paths_in, Args, CliError, Inputs, Printer, Result, BEACON_PORT,
    EXIT_FAILED, STATUS_PORT,
};
use crate::doctor::uuid_matches;
use crate::json::PyStr;
use crate::py_int::PyInt;
use crate::python_casefold::casefold;
use crate::redact::{redact, redact_text, show_path};
use crate::service::ServiceManager;
use crate::state_lock::Error;
use std::fs::{self, Metadata};
use std::io;
use std::path::{Path, PathBuf};

#[derive(Default, Debug, PartialEq, Eq)]
pub struct PurgePlan {
    pub delete: Vec<PathBuf>,
    pub folders: Vec<PathBuf>,
    pub keep: Vec<PathBuf>,
}

// agiw/cli.py: def _link_or_reparse(path, info)
fn link_or_reparse(
    path: &Path,
    info: &Metadata,
    is_reparse: &impl Fn(&Path, &Metadata) -> bool,
) -> bool {
    info.is_symlink() || path.is_symlink() || is_reparse(path, info)
}

// agiw/cli.py: def purge_plan(state_dir)
fn children(dir: &Path) -> Result<Vec<PathBuf>> {
    let entries = fs::read_dir(dir).and_then(|entries| {
        entries
            .map(|entry| entry.map(|e| e.path()))
            .collect::<io::Result<Vec<_>>>()
    });
    let mut paths = entries.map_err(|e| Error::io(e, Some(dir)))?;
    paths.sort();
    Ok(paths)
}

// agiw/cli.py: def purge_plan(state_dir)
fn temporary(name: &str) -> bool {
    name.starts_with('.') && name.ends_with(".tmp")
}

// agiw/cli.py: def purge_plan(state_dir)
pub fn purge_plan(state_dir: &Path) -> Result<PurgePlan> {
    purge_plan_with(state_dir, |_, _| false)
}

// agiw/cli.py: def purge_plan(state_dir)
fn purge_plan_with(
    state_dir: &Path,
    is_reparse: impl Fn(&Path, &Metadata) -> bool,
) -> Result<PurgePlan> {
    let mut plan = PurgePlan::default();
    let info = match state_dir.symlink_metadata() {
        Ok(info) => info,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(plan),
        Err(e) => return Err(Error::io(e, Some(state_dir)).into()),
    };
    if !info.is_dir() || link_or_reparse(state_dir, &info, &is_reparse) {
        return Err(CliError::new(
            "the state folder is a link or not a folder; nothing was deleted",
            EXIT_FAILED,
        ));
    }
    for path in children(state_dir)? {
        let entry = path.file_name().expect("entry").to_str().unwrap_or("");
        let meta = path
            .symlink_metadata()
            .map_err(|e| Error::io(e, Some(&path)))?;
        if link_or_reparse(&path, &meta, &is_reparse) {
            plan.keep.push(path);
        } else if entry == "trusted" && meta.is_dir() {
            for record in children(&path)? {
                let name = record.file_name().expect("record").to_str().unwrap_or("");
                let base = name.split(".quarantined-").next().expect("base");
                let known = base
                    .strip_suffix(".json")
                    .is_some_and(|s| uuid_matches(&casefold(s)));
                let info = record
                    .symlink_metadata()
                    .map_err(|e| Error::io(e, Some(&record)))?;
                if !link_or_reparse(&record, &info, &is_reparse)
                    && info.is_file()
                    && (known || temporary(name))
                {
                    plan.delete.push(record);
                } else {
                    plan.keep.push(record);
                }
            }
            plan.folders.push(path);
        } else if meta.is_file()
            && (matches!(
                entry,
                "identity.json" | "identity.backup.json" | "control-token" | "peers.json"
            ) || temporary(entry))
        {
            plan.delete.push(path);
        } else {
            plan.keep.push(path);
        }
    }
    plan.folders.push(state_dir.to_owned());
    Ok(plan)
}

// agiw/cli.py: def _purge_token(state_dir)
pub fn purge_token(state_dir: &Path, io: &impl Inputs) -> Result<String> {
    for path in children(state_dir)? {
        let name = path.file_name().expect("entry").to_str().unwrap_or("");
        if name != "control-token" && casefold(name) == "control-token" {
            return Err(CliError::raised(
                "PERMISSIONERROR",
                "a case variant of control-token exists",
            ));
        }
    }
    let value = io.unseal_private(&state_dir.join("control-token"), "agiw-peer control-token")?;
    if value.len() != 64 || !value.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f')) {
        return Err(CliError::raised("VALUEERROR", "invalid control token"));
    }
    Ok(value)
}

// agiw/cli.py: def refuse(reason)
fn refuse(reason: String) -> CliError {
    CliError::new(format!("{reason}. Stop any running `agiw serve` using this state folder (Ctrl-C, or `agiw service uninstall`), and pass its --status-port to uninstall; nothing was deleted from the state folder."),EXIT_FAILED)
}

// agiw/cli.py: def peer_link_answers(state_dir, port, probe=None)
pub fn peer_link_answers(state_dir: &Path, port: &PyInt, io: &impl Inputs) -> Result<bool> {
    match state_dir.join("control-token").symlink_metadata() {
        Ok(_) => {
            purge_token(state_dir, io).map_err(|e| {
                if e.code == "KEYBOARDINTERRUPT" {
                    return e;
                }
                refuse(format!(
                    "the control token could not be safely read ({})",
                    class(e.code)
                ))
            })?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(refuse(format!(
                "the control token could not be checked ({})",
                class(crate::fleet::os_error_code(&e))
            )))
        }
    }
    let status = PyInt::from_i128(STATUS_PORT.into());
    let beacon = PyInt::from_i128(BEACON_PORT.into());
    let ports = [(port, "tcp"), (&status, "tcp"), (&beacon, "udp")];
    for (i, (checked, proto)) in ports.into_iter().enumerate() {
        if i == 1 && port == &status {
            continue;
        }
        let state = io.probe(checked, proto).map_err(|e| {
            if crate::service::os_error_class(e.code).is_none() && e.code != "LOOSESECRET" {
                return e;
            }
            refuse(format!(
                "{proto}/{checked} could not be checked ({})",
                class(e.code)
            ))
        })?;
        if state != "free" {
            return Err(refuse(format!("{proto}/{checked} is {state}")));
        }
    }
    Ok(false)
}

// agiw/cli.py: def cmd_uninstall(args, out, manager, probe=None)
pub fn cmd_uninstall(
    args: &Args,
    out: &mut impl Printer,
    manager: &mut ServiceManager,
    windows_registry: bool,
    io: &mut impl Inputs,
) -> Result<i32> {
    let steps = manager.uninstall(io)?;
    let home = manager.home.to_str();
    for step in &steps {
        out.unicode_line(
            &(PyStr::from("login service: ") + &redact_text(&show_paths_in(step, home)?, home)?),
        )?;
    }
    if !args.flag("purge_keys") || !args.flag("yes") {
        return uninstall(args, out, home, windows_registry, io);
    }
    let result = if steps
        .iter()
        .any(|step| step.starts_with("removed ") || step.starts_with("stopped "))
    {
        "the login service was removed".into()
    } else if steps.is_empty() {
        "no agiw service was installed".into()
    } else {
        steps.join("; ")
    };
    let refusal = |e: CliError| {
        if matches!(e.code, "CLIERROR" | "CONTROLUNREACHABLE") {
            CliError::new(
                PyStr::from(result.as_str()) + "; no key file was deleted: " + &e.message,
                e.exit,
            )
        } else {
            e
        }
    };
    let mut lock = hold_state_lock(io, &args.state_path()?, EXIT_FAILED).map_err(refusal)?;
    let result = uninstall(args, out, home, windows_registry, io)
        .map_err(refusal)
        .and_then(|code| {
            if let Err(e) = lock.remove_if_state_gone() {
                out.unicode_line(
                    &(PyStr::from("could not remove the state lock file: ")
                        + &show_path(lock.path(), home)?
                        + format!(" ({}: {})", class(e.code), redact(&e.message, home)?).as_str()),
                )?;
                return Ok(EXIT_FAILED);
            }
            Ok(code)
        });
    lock.release()?;
    result
}

// agiw/cli.py: def _cmd_uninstall(args, out, manager, probe=None)
fn uninstall(
    args: &Args,
    out: &mut impl Printer,
    home: Option<&str>,
    windows_registry: bool,
    io: &mut impl Inputs,
) -> Result<i32> {
    if !args.flag("purge_keys") {
        out.line("pairing keys kept; `agiw uninstall --purge-keys` lists what would be deleted")?;
        return Ok(0);
    }
    let yes = args.flag("yes");
    if yes {
        peer_link_answers(&args.state_path()?, args.port("status_port"), io)?;
    }
    let plan = purge_plan_with(&args.state_path()?, |path, info| io.is_reparse(path, info))?;
    let verb = if yes { "deleting" } else { "would delete" };
    for path in &plan.delete {
        out.unicode_line(&(PyStr::from(verb) + ": " + &show_path(path, home)?))?;
    }
    if windows_registry {
        out.line(&format!(r"{verb}: this account's pairing generations under HKCU\Software\AGIW\PeerLink\TrustGenerations"))?;
    }
    for path in &plan.keep {
        out.unicode_line(
            &(PyStr::from("left in place (not created by agiw): ") + &show_path(path, home)?),
        )?;
    }
    if !yes {
        out.line("keys: dry run, no key files were deleted. Add --yes to delete these files. Your other machines keep their side; run `agiw unpair <this machine>` there.")?;
        return Ok(0);
    }
    let mut deleted = 0;
    let mut failed = 0;
    for path in &plan.delete {
        match fs::remove_file(path) {
            Ok(()) => deleted += 1,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                failed += 1;
                let err = Error::io(e, Some(path));
                out.unicode_line(
                    &(PyStr::from("could not delete: ")
                        + &show_path(path, home)?
                        + format!(" ({}: {})", class(err.code), redact(&err.message, home)?)
                            .as_str()),
                )?;
            }
        }
    }
    let revoke_error = if windows_registry {
        match io.revoke_all() {
            Err(e) if e.code == "KEYBOARDINTERRUPT" => return Err(e),
            result => result.err(),
        }
    } else {
        None
    };
    for folder in &plan.folders {
        drop(fs::remove_dir(folder));
    }
    if plan.delete.is_empty() && !windows_registry {
        out.line("no agiw keys found to delete")?;
        return Ok(0);
    }
    let failures = if failed > 0 {
        format!("; {failed} file(s) could not be deleted")
    } else {
        String::new()
    };
    out.line(&format!("deleted {deleted} file(s){failures}. Run `agiw unpair <this machine>` on your other machines."))?;
    if let Some(e) = revoke_error {
        out.unicode_line(
            &(PyStr::from("revoking the Windows pairing generations failed (")
                + class(e.code)
                + ": "
                + &redact_text(&e.message, home)?
                + ")"),
        )?;
        return Ok(EXIT_FAILED);
    }
    Ok(i32::from(failed > 0))
}
