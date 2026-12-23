use crate::cli::{self, CliError, EXIT_FAILED};
use crate::free_pool_lane::{which, CS_PATH};
use crate::nisi_v02::bytes;
use crate::service::ServiceManager;
use std::fs::File;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

// agiw/service.py: def _render_launchd(self)
fn recorded(home: &Path) -> Option<PathBuf> {
    let mut manager =
        ServiceManager::new("mac", vec![], vec![], home, "", Default::default()).ok()?;
    let data = bytes(&manager.definition_path(), 1024 * 1024).ok()?;
    let (_, array) = std::str::from_utf8(&data)
        .ok()?
        .split_once("<key>ProgramArguments</key>")?;
    let (mut body, _) = array
        .trim_start()
        .strip_prefix("<array>")?
        .split_once("</array>")?;
    let mut args = Vec::new();
    while !body.trim_start().is_empty() {
        let (raw, rest) = body
            .trim_start()
            .strip_prefix("<string>")?
            .split_once("</string>")?;
        args.push(
            raw.replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&amp;", "&"),
        );
        body = rest;
    }
    let [exe, flag, module, tail @ ..] = args.as_slice() else {
        return None;
    };
    if flag != "-m" || module != "agiw" {
        return None;
    }
    let serve = tail
        .windows(2)
        .position(|pair| pair == ["serve", "--service"])?;
    manager.python.clone_from(exe);
    manager.serve_args = tail[..serve].iter().map(Into::into).collect();
    manager.serve_options = tail[serve + 2..].iter().map(Into::into).collect();
    (manager.render().ok()? == data).then(|| PathBuf::from(exe))
}

// agiw/service.py: def _default_python(self)
fn script_python(script: &Path, entry: &str) -> Option<PathBuf> {
    let script = script.canonicalize().ok()?;
    if !agiw_posix_sys::access_executable(&script) {
        return None;
    }
    let data = bytes(&script, 16 * 1024).ok()?;
    let text = std::str::from_utf8(&data).ok()?;
    if !text.lines().any(|line| line.trim() == entry) {
        return None;
    }
    let mut lines = text.lines();
    let shebang = lines.next()?.strip_prefix("#!")?.trim();
    let exe = if shebang == "/bin/sh" {
        let word = lines
            .next()?
            .strip_prefix("'''exec' ")?
            .strip_suffix(" \"$0\" \"$@\"")?;
        word.strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(word)
    } else {
        shebang
    };
    Some(PathBuf::from(exe))
}

// agiw/service.py: def _default_python(self)
fn version(text: &str) -> Option<u32> {
    let minor = text.strip_prefix("3.")?.parse().ok()?;
    (minor >= 9).then_some(minor)
}

// agiw/service.py: def _default_python(self)
fn venv_version(cfg: &Path, target: &str) -> Option<u32> {
    let data = bytes(cfg, 16 * 1024).ok()?;
    let configured = std::str::from_utf8(&data).ok()?.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        matches!(key.trim(), "version" | "version_info").then(|| value.trim())
    });
    let Some(configured) = configured else {
        return version(target);
    };
    let major_minor = configured
        .match_indices('.')
        .nth(1)
        .map_or(configured, |(end, _)| &configured[..end]);
    let minor = version(major_minor)?;
    (matches!(target, "" | "3") || version(target) == Some(minor)).then_some(minor)
}

// agiw/service.py: def _default_python(self)
fn package_files(site: &Path) -> bool {
    [
        "agiw/__init__.py",
        "agiw/__main__.py",
        "agiw/cli.py",
        "agiw/contract.py",
        "agiw/doctor.py",
        "agiw/redact.py",
        "agiw/service.py",
        "agiw/state_lock.py",
        "peer_link.py",
        "machine_state.py",
    ]
    .iter()
    .all(|name| {
        let path = site.join(name);
        path.is_file()
            && File::options()
                .read(true)
                .custom_flags(agiw_posix_sys::O_NONBLOCK)
                .open(path)
                .and_then(|file| file.metadata())
                .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
    })
}

// CPython 3.13, Lib/site.py: def addsitedir(sitedir, known_paths=None)
fn installed(site: &Path) -> bool {
    if package_files(site) {
        return true;
    }
    let Ok(entries) = site.read_dir() else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        if !name.as_encoded_bytes().ends_with(b".pth") || name.as_encoded_bytes().starts_with(b".")
        {
            return false;
        }
        let Ok(data) = bytes(&entry.path(), 1024 * 1024) else {
            return false;
        };
        let Ok(paths) = std::str::from_utf8(data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&data))
        else {
            return false;
        };
        paths.lines().map(str::trim_end).any(|line| {
            !line.is_empty()
                && !line.starts_with('#')
                && !line.starts_with("import ")
                && !line.starts_with("import\t")
                && package_files(&site.join(line))
        })
    })
}

// agiw/service.py: def _default_python(self)
fn usable(exe: &Path, home: &Path) -> Option<String> {
    let name = exe.file_name()?.to_str()?.strip_prefix("python")?;
    if !exe.is_absolute()
        || exe.to_str()?.chars().any(char::is_control)
        || !exe.is_file()
        || !agiw_posix_sys::access_executable(exe)
        || !(matches!(name, "" | "3") || version(name).is_some())
    {
        return None;
    }
    let resolved = exe.canonicalize().ok()?;
    let target = resolved.file_name()?.to_str()?.strip_prefix("python")?;
    let prefix = exe.parent()?.parent()?;
    let cfg = prefix.join("pyvenv.cfg");
    let venv = cfg.try_exists().ok()?;
    let (prefix, minor) = if venv {
        (prefix, venv_version(&cfg, target)?)
    } else {
        (resolved.parent()?.parent()?, version(target)?)
    };
    let relative = format!("lib/python3.{minor}/site-packages");
    let user_site = if prefix
        .components()
        .any(|c| c.as_os_str() == "Python.framework")
    {
        home.join(format!("Library/Python/3.{minor}/lib/python/site-packages"))
    } else {
        home.join(".local").join(&relative)
    };
    if !installed(&prefix.join(relative)) && (venv || !installed(&user_site)) {
        return None;
    }
    ServiceManager::default_python("mac", exe, prefix)
        .into_string()
        .ok()
}

// agiw/service.py: def _default_python(self)
pub fn resolve(home: &Path, executable: Option<&Path>, path: Option<&str>) -> cli::Result<String> {
    const CLI: &str = "from agiw.cli import main";
    const ORCHESTRATOR: &str = "from agiw.orchestrator_mcp import main";
    const REFUSAL: &str = "cannot verify a Python 3.9+ installation with the files needed to import agiw. Check the CLI installation with pipx or uv";
    let adjacent = executable.and_then(Path::parent);
    let nearby = ["agiw", "python3", "python", "agiw-orchestrator"]
        .into_iter()
        .filter_map(|name| {
            let file = adjacent?.join(name);
            match name {
                "agiw" => script_python(&file, CLI),
                "agiw-orchestrator" => script_python(&file, ORCHESTRATOR),
                _ => Some(file),
            }
        });
    let dirs = || {
        path.unwrap_or(CS_PATH)
            .split(':')
            .map(Path::new)
            .filter(|p| p.is_absolute())
    };
    nearby
        .chain(dirs().filter_map(|dir| script_python(&dir.join("agiw"), CLI)))
        .chain(dirs().filter_map(|dir| which("python3", dir.to_str()).map(PathBuf::from)))
        .chain(std::iter::once_with(|| recorded(home)).flatten())
        .find_map(|exe| usable(&exe, home))
        .ok_or_else(|| CliError::new(REFUSAL, EXIT_FAILED))
}
