use crate::argparse::{ArgumentParser, Parsed};
use crate::bundle_nisi::pure_path;
use crate::freeze_build_inputs::freeze_inputs;
use crate::json::{self, PyStr, Value};
use crate::mem_guard_common::{filename, os_error};
use crate::python_str::fsdecode;
use crate::service::{os_error_class, plist_element};
use crate::{posix_path, release_manifest, tool_programs, urandom};
use agiw_posix_sys::{openat_read, O_DIRECTORY, O_NOFOLLOW, O_NONBLOCK};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, File, Permissions, TryLockError};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

type Result<T> = std::result::Result<T, String>;

// freeze_build_inputs.py: def freeze_inputs(source_fd, destination, inputs)
fn exception(code: &str, message: &str) -> String {
    let class = match code {
        "VALUEERROR" => "ValueError",
        "TYPEERROR" => "TypeError",
        "KEYERROR" => "KeyError",
        "JSONDECODEERROR" => "json.decoder.JSONDecodeError",
        "UNICODEENCODEERROR" => "UnicodeEncodeError",
        "UNICODEDECODEERROR" => "UnicodeDecodeError",
        "RECURSIONERROR" => "RecursionError",
        _ => os_error_class(code).unwrap_or(code),
    };
    format!("{class}: {message}")
}

// CPython 3.13, Objects/exceptions.c: OSError_str(self)
fn failure(error: io::Error, first: Option<&Path>, second: Option<&Path>) -> String {
    if error.raw_os_error().is_none() {
        return format!("OSError: {error}");
    }
    let error = os_error(&error, first.map(filename), second.map(filename));
    exception(error.code(), &error.text())
}

// CPython 3.13, Lib/pathlib/_local.py: def open(self, mode='r', buffering=-1, encoding=None, errors=None, newline=None)
pub(crate) fn at(path: &Path) -> impl FnOnce(io::Error) -> String + '_ {
    move |error| failure(error, Some(path), None)
}

// CPython 3.13, Lib/os.py: def fdopen(fd, mode="r", buffering=-1, encoding=None, *args, **kwargs)
fn bare(error: io::Error) -> String {
    failure(error, None, None)
}

// build.sh and package-release.sh: PYFREEZE, freeze_build_inputs.py: def freeze_inputs(source_fd, destination, inputs)
fn freeze(args: &[OsString]) -> Result<()> {
    let missing = "IndexError: list index out of range";
    let root = Path::new(args.first().ok_or(missing)?);
    let directory = File::options()
        .read(true)
        .custom_flags(O_DIRECTORY | O_NOFOLLOW)
        .open(root)
        .map_err(at(root))?;
    let name = Path::new("freeze_build_inputs.py");
    let helper = openat_read(&directory, name.as_os_str(), false).map_err(at(name))?;
    let info = helper.metadata().map_err(bare)?;
    if info.is_dir() {
        use std::os::fd::AsRawFd;
        let error = os_error(
            &io::Error::from_raw_os_error(21),
            Some(helper.as_raw_fd().to_string()),
            None,
        );
        return Err(exception(error.code(), &error.text()));
    }
    if !info.is_file() {
        return Err("Nonregular build input helper".into());
    }
    use std::io::BufRead;
    let mut defined = false;
    for line in io::BufReader::new(helper).split(b'\n') {
        let line = line.map_err(bare)?;
        let mut words = line
            .split(|b| b.is_ascii_whitespace() || *b == b'(')
            .filter(|word| !word.is_empty());
        if words.next() == Some(b"def".as_slice())
            && words.next() == Some(b"freeze_inputs".as_slice())
        {
            defined = true;
        }
    }
    if !defined {
        return Err("KeyError: 'freeze_inputs'".into());
    }
    let destination = pure_path(Path::new(args.get(1).ok_or(missing)?));
    freeze_inputs(&directory, &destination, &args[2..])
        .map_err(|error| exception(error.code, &error.message))
}

// CPython 3.13, Lib/pathlib/_local.py: def parent(self)
fn parent(destination: &Path) -> &Path {
    destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

// CPython 3.13, Lib/posixpath.py: def abspath(path)
fn absolute(path: &Path) -> Result<PathBuf> {
    posix_path::absolute_path(path).map_err(|(code, message)| exception(code, &message))
}

// CPython 3.13, Lib/tempfile.py: def _mkstemp_inner(dir, pre, suf, flags, output_type)
fn temporary<T>(
    directory: &Path,
    prefix: &str,
    kind: &str,
    create: impl Fn(&Path) -> io::Result<T>,
) -> Result<(PathBuf, T)> {
    urandom::temporary(directory, prefix, 20, create).map_err(|error| match error {
        urandom::TempError::Entropy(e) => bare(e),
        urandom::TempError::Create(path, e) => at(&path)(e),
        urandom::TempError::Exhausted => {
            format!("FileExistsError: [Errno 17] No usable temporary {kind} name found")
        }
    })
}

// build.sh: PY, os.rename(src, dst)
fn rename(source: &Path, destination: &Path) -> Result<()> {
    fs::rename(source, destination).map_err(|e| failure(e, Some(source), Some(destination)))
}

// build.sh: PY, tempfile.mkdtemp(prefix, dir) and shutil.rmtree(path)
fn replace_app(source: &Path, destination: &Path) -> Result<()> {
    if destination.is_symlink() {
        return Err("Refusing to replace a symlink at the application destination.".into());
    }
    if !destination.exists() {
        return rename(source, destination);
    }
    let name = match destination.components().next_back() {
        Some(std::path::Component::Normal(name)) => name,
        Some(std::path::Component::ParentDir) => OsStr::new(".."),
        _ => OsStr::new(""),
    };
    let (backup_root, ()) = temporary(
        parent(destination),
        ".inference-monitor-backup.",
        "directory",
        |path| DirBuilder::new().mode(0o700).create(path),
    )?;
    let backup_root = absolute(&backup_root)?;
    let backup = backup_root.join(name);
    rename(destination, &backup)?;
    if let Err(error) = rename(source, destination) {
        rename(&backup, destination)?;
        fs::remove_dir(&backup_root).map_err(at(&backup_root))?;
        return Err(error);
    }
    fs::remove_dir_all(&backup_root).map_err(at(&backup_root))
}

// CPython 3.13, Python/ceval.c: _PyEval_UnpackIterableStackRef
fn unpack_error(count: usize, expected: usize) -> String {
    if count > expected {
        format!("ValueError: too many values to unpack (expected {expected})")
    } else {
        format!("ValueError: not enough values to unpack (expected {expected}, got {count})")
    }
}

// build.sh: PY, fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
fn install(args: &[OsString]) -> Result<PyStr> {
    let [source, destination] = args else {
        return Err(unpack_error(args.len(), 2));
    };
    let source = pure_path(Path::new(source));
    let destination = pure_path(Path::new(destination));
    let home = env::var_os("HOME")
        .or_else(|| agiw_posix_sys::passwd_home(None))
        .ok_or("RuntimeError: Could not determine home directory.")?;
    let home = if home.is_empty() {
        Path::new("/")
    } else {
        Path::new(&home)
    };
    let state = pure_path(&home.join(".local/state/inference-monitor"));
    let mkdir = || DirBuilder::new().mode(0o700).create(&state);
    let mut result = mkdir();
    if result
        .as_ref()
        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    {
        let parent = parent(&state);
        fs::create_dir_all(parent).map_err(at(parent))?;
        result = mkdir();
    }
    if let Err(error) = result {
        if !state.is_dir() {
            return Err(at(&state)(error));
        }
    }
    let path = state.join("app.lock");
    let lock = File::options()
        .read(true)
        .append(true)
        .create(true)
        .open(&path)
        .map_err(at(&path))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Err("Inference Monitor is running. Quit it before rebuilding; the installed app was not changed.".into()),
        Err(TryLockError::Error(error)) => return Err(bare(error)),
    }
    replace_app(&source, &destination)?;
    drop(lock);
    Ok(PyStr::from("Built, signed, and installed: ")
        + &fsdecode(destination.as_os_str())
        + "\nThe app has not been launched.\n")
}

// package-release.sh: PY, Path(out).write_text(json.dumps(record, indent=2, sort_keys=True) + '\n')
fn manifest(args: &[OsString]) -> Result<()> {
    let [out, frozen, commit, dirty, script_hash, version, build, bundle_id, arch, xcode, sdk, swiftc, cargo, rustc, mcp_hash, dmg, install, monitor_server, app, inputs @ ..] =
        args
    else {
        return Err(format!(
            "ValueError: not enough values to unpack (expected at least 19, got {})",
            args.len()
        ));
    };
    let mut legal = Value::Object(Vec::new());
    for name in ["LICENSE", "NOTICE"] {
        legal.set(
            name,
            Value::Array(vec![
                Value::string(name),
                Value::string(format!(
                    "Inference Monitor.app/Contents/Resources/Legal/{name}"
                )),
            ]),
        );
    }
    let hashes = release_manifest::input_hashes(Path::new(frozen), inputs)?;
    let string = |text: &OsStr| Value::string(fsdecode(text));
    let mut record = Value::object(vec![
        ("kind", Value::string("agiw.monitor.release-candidate.v1")),
        ("sourceCommit", string(commit)),
        ("sourceDirty", Value::Bool(dirty == "1")),
        ("releaseScriptSha256", string(script_hash)),
        ("version", string(version)),
        ("build", string(build)),
        ("bundleId", string(bundle_id)),
        ("architecture", string(arch)),
        ("monitorServer", string(monitor_server)),
        ("xcodeVersion", string(xcode)),
        ("macosSdkVersion", string(sdk)),
        ("swiftcVersion", string(swiftc)),
        ("cargoVersion", string(cargo)),
        ("rustcVersion", string(rustc)),
        (
            "mcpServer",
            Value::object(vec![
                (
                    "path",
                    Value::string("Inference Monitor.app/Contents/MacOS/agiw-orchestrator"),
                ),
                ("sha256", string(mcp_hash)),
            ]),
        ),
        ("dmgSha256BeforeNotarization", string(dmg)),
        ("candidateStatus", Value::string("signed_unnotarized")),
        ("installationNoteSha256", string(install)),
        ("legalFiles", legal),
        ("inputSha256", hashes),
    ]);
    if monitor_server == "rust" {
        record.set(
            "rustBinarySha256",
            release_manifest::binary_hashes(Path::new(app))?,
        );
    }
    let options = json::Dumps {
        separators: json::INDENTED,
        indent: Some(2),
        sort_keys: true,
    };
    let out = pure_path(Path::new(out));
    let text = json::dumps(&record, options) + "\n";
    let mut file = File::create(&out).map_err(at(&out))?;
    file.write_all(text.as_bytes()).map_err(bare)?;
    agiw_posix_sys::peer_feed::finish_write(file).map_err(bare)
}

// login-agent.sh: PY, os.environ.get(key, default)
fn environment() -> Result<Vec<(&'static str, OsString)>> {
    const HOSTS: &str = "AGIW_SHARE_HOSTS";
    const USER: &str = "AGIW_SHARE_USERNAME";
    const DATA: &str = "AGIW_ECI_TUNING_DATASET_DIR";
    let hosts = env::var_os(HOSTS).unwrap_or_default();
    let user = env::var_os(USER).unwrap_or_default();
    if hosts.is_empty() != user.is_empty() {
        return Err("Set both AGIW_SHARE_HOSTS and AGIW_SHARE_USERNAME, or neither.".into());
    }
    let mut variables = Vec::new();
    if let Some(dataset) = env::var_os(DATA) {
        if !Path::new(&dataset).is_absolute() {
            return Err(
                "AGIW_ECI_TUNING_DATASET_DIR must be an absolute path when exported.".into(),
            );
        }
        variables.push((DATA, dataset));
    }
    if !hosts.is_empty() {
        variables.push((HOSTS, hosts));
        variables.push((USER, user));
    }
    Ok(variables)
}

// login-agent.sh: PY, plistlib.dumps(config, sort_keys=True)
fn plist(binary: &Path, state: &Path) -> Result<Vec<u8>> {
    let string = |value: &OsStr| {
        plist_element(fsdecode(value)).map_err(|error| exception(error.code, &error.message))
    };
    let variables = environment()?;
    let mut xml = String::from(concat!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
        "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
        "<plist version=\"1.0\">\n<dict>\n",
    ));
    if !variables.is_empty() {
        xml.push_str("\t<key>EnvironmentVariables</key>\n\t<dict>\n");
        for (name, value) in variables {
            xml.push_str(&format!("\t\t<key>{name}</key>\n\t\t{}\n", string(&value)?));
        }
        xml.push_str("\t</dict>\n");
    }
    let binary = string(binary.as_os_str())?;
    let log = |name: &str| string(pure_path(&state.join(name)).as_os_str());
    let stderr = log("launchd.stderr.log")?;
    let stdout = log("launchd.stdout.log")?;
    xml.push_str(&format!(concat!(
        "\t<key>KeepAlive</key>\n\t<dict>\n\t\t<key>SuccessfulExit</key>\n\t\t<false/>\n\t</dict>\n",
        "\t<key>Label</key>\n\t<string>local.codemode.inference-monitor.login</string>\n",
        "\t<key>LimitLoadToSessionType</key>\n\t<string>Aqua</string>\n",
        "\t<key>ProcessType</key>\n\t<string>Interactive</string>\n",
        "\t<key>ProgramArguments</key>\n\t<array>\n\t\t{}\n\t</array>\n",
        "\t<key>RunAtLoad</key>\n\t<true/>\n",
        "\t<key>StandardErrorPath</key>\n\t{}\n",
        "\t<key>StandardOutPath</key>\n\t{}\n",
        "\t<key>ThrottleInterval</key>\n\t<integer>10</integer>\n</dict>\n</plist>\n",
    ), binary, stderr, stdout));
    Ok(xml.into_bytes())
}

// login-agent.sh: PY, os.fchmod(existing, 0o600)
fn existing_agent(destination: &Path, raw: &[u8]) -> Result<()> {
    let mut existing = File::options()
        .read(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(destination)
        .map_err(|_| "Refusing to open an unsafe login agent")?;
    let info = existing.metadata().map_err(bare)?;
    if !info.is_file() || info.uid() != agiw_posix_sys::getuid() || info.nlink() != 1 {
        return Err("Refusing to replace an unsafe login agent".into());
    }
    let mut data = Vec::new();
    existing.read_to_end(&mut data).map_err(bare)?;
    if data != raw {
        return Err("A different login agent already exists; inspect it before replacing".into());
    }
    existing
        .set_permissions(Permissions::from_mode(0o600))
        .map_err(bare)
}

// login-agent.sh: PY, tempfile.mkstemp(prefix, dir) and os.replace(temp, destination)
fn login_agent(args: &[OsString]) -> Result<()> {
    let [binary, destination, state] = args else {
        return Err(unpack_error(args.len(), 3));
    };
    let destination = pure_path(Path::new(destination));
    let raw = plist(&pure_path(Path::new(binary)), Path::new(state))?;
    if destination.exists() || destination.is_symlink() {
        return existing_agent(&destination, &raw);
    }
    let directory = absolute(parent(&destination))?;
    let (temp, mut output) = temporary(&directory, ".inference-monitor-login.", "file", |path| {
        File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(O_NOFOLLOW)
            .open(path)
    })?;
    let result = (|| {
        output.write_all(&raw).map_err(bare)?;
        output.flush().map_err(bare)?;
        output.sync_all().map_err(bare)?;
        agiw_posix_sys::peer_feed::finish_write(output).map_err(bare)?;
        fs::set_permissions(&temp, Permissions::from_mode(0o600)).map_err(at(&temp))?;
        rename(&temp, &destination)
    })();
    if temp.exists() {
        fs::remove_file(&temp).map_err(at(&temp))?;
    }
    result
}

// CPython 3.13, Lib/argparse.py: def parse_args(self, args=None, namespace=None)
pub fn main() -> ExitCode {
    let mut parser = ArgumentParser::new("agiw-build-glue", None);
    parser.add_subparsers("block", true);
    for (name, usage) in [
        ("build-freeze", "build.sh ROOT DESTINATION [INPUT ...]"),
        ("build-install", "build.sh STAGED_APP DESTINATION"),
        ("release-freeze", "package-release.sh ROOT DESTINATION [INPUT ...]"),
        ("release-manifest", "package-release.sh OUT FROZEN COMMIT DIRTY SCRIPT_HASH VERSION BUILD BUNDLE_ID ARCH XCODE SDK SWIFTC CARGO_VERSION RUSTC_VERSION MCP_HASH DMG_HASH INSTALL_HASH MONITOR_SERVER APP [INPUT ...]"),
        ("login-agent", "login-agent.sh BINARY DESTINATION STATE"),
    ] {
        parser.add_parser(name, Some(usage));
    }
    let mut args = env::args_os().skip(1);
    let command = args.next().map(|arg| fsdecode(&arg));
    let namespace = match parser.parse_py_args(command.as_slice(), None) {
        Parsed::Exit {
            code,
            stdout,
            stderr,
        } => return tool_programs::finish(code, &stdout, &stderr),
        Parsed::Namespace(namespace) => namespace,
    };
    let args: Vec<_> = args.collect();
    let result = match namespace.get("block").and_then(|v| v.as_str()) {
        Some("build-freeze" | "release-freeze") => freeze(&args).map(|()| PyStr::new()),
        Some("build-install") => install(&args),
        Some("release-manifest") => manifest(&args).map(|()| PyStr::new()),
        Some("login-agent") => login_agent(&args).map(|()| PyStr::new()),
        _ => return ExitCode::from(2),
    };
    match result {
        Ok(stdout) => tool_programs::finish(0, &stdout, ""),
        Err(message) => tool_programs::finish(1, "", &(message + "\n")),
    }
}
