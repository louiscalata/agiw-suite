mod owners;
mod tar;

use crate::mem_guard_common::{filename, os_error};
use crate::python_str::{strip, universal_newlines, utf8_decode};
use crate::{posix_path, sha256 as hash};
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

const DEFAULT_DESTINATION: &str = "/opt/cursor/artifacts/build-inputs";
const NOTES: &str = r"mac-sync: candidate web and jaryo files from build.sh resources.
sync-web.sh: not in this repository. Mac receipt path is ~/agiw-suite-appstore/scripts/sync-web.sh.
Do not copy this bundle onto the dirty App Store tree at HEAD 317aad2.
That unsigned Debug build is not this head and is not Jaryo acceptance.
appstore-distribution.sh: not in this repository. Its 27A266a pin was not changed and must not be skipped.
This bundle is the Jaryo web and Windows edition inputs. It is not the Mac wrapper archive.
A wrapper archive must pass scripts/check-wrapper-archive.py, including DemoGolden/demo-idle.json.
The Mac restricted edition may omit online-code-mode.mjs. The Windows web retains Model Tuning Tool compatibility hooks; Windows repair stays denied.
Xcode 27B52 was the only measured install. Compatibility of that pin was not verified here.
windows-edition: files named by windows/install.ps1, that script, and windows/tests. No .git directory.
pipe-host tests and installer/wxs-reader.test.mjs are not in this checkout.
The PC listen EACCES result on %TEMP%\*.sock stays a blocked test in that other tree. It was not skipped here.
WiX is not installed by this export. A parent may install the free official toolchain. That is not MSI acceptance.
The Windows review is not a pass. The Mac checks had no passing flags.
";

pub type OwnerNames = Box<dyn Fn(u32, u32) -> io::Result<(OsString, OsString)>>;

pub struct Exporter {
    names: OwnerNames,
    git: Box<dyn Fn() -> Command>,
}

// export-build-inputs.py: def bash_resources(path)
fn read_text(path: &Path) -> io::Result<String> {
    let bytes = fs::read(path).map_err(|error| {
        if error.raw_os_error().is_none() {
            return error;
        }
        let detail = os_error(&error, Some(filename(path)), None);
        let class = match error.kind() {
            io::ErrorKind::NotFound => "FileNotFoundError",
            io::ErrorKind::PermissionDenied => "PermissionError",
            io::ErrorKind::IsADirectory => "IsADirectoryError",
            io::ErrorKind::NotADirectory => "NotADirectoryError",
            _ => "OSError",
        };
        io::Error::other(format!("{class}: {}", detail.text()))
    })?;
    let text = utf8_decode(&bytes)
        .map_err(|error| io::Error::other(format!("UnicodeDecodeError: {error}")))?;
    Ok(universal_newlines(&text))
}

// export-build-inputs.py: def bash_resources(path)
pub fn bash_resources(path: &Path) -> io::Result<Vec<String>> {
    let text = read_text(path)?;
    let block = text
        .split_once("resources=(")
        .and_then(|(_, tail)| tail.split_once(')'))
        .ok_or_else(|| io::Error::other(format!("No resources array in {}", path.display())))?
        .0;
    let names: Vec<_> = block
        .split(|c: char| !c.is_ascii_alphanumeric() && !"_./-".contains(c))
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect();
    if names.is_empty() {
        return Err(io::Error::other(format!(
            "Empty resources array in {}",
            path.display()
        )));
    }
    Ok(names)
}

// export-build-inputs.py: def ps_quoted_lists(path)
pub fn ps_quoted_lists(path: &Path) -> io::Result<Vec<Vec<String>>> {
    let text = read_text(path)?;
    let mut rest = text.as_str();
    let mut lists = Vec::new();
    while let Some((_, tail)) = rest.split_once("foreach ($file in ") {
        let Some((mut block, after)) = tail.split_once(')') else {
            break;
        };
        rest = after;
        let mut names = Vec::new();
        while let Some((_, quoted)) = block.split_once('\'') {
            let Some((name, tail)) = quoted.split_once('\'') else {
                break;
            };
            if name.is_empty() {
                block = quoted;
            } else {
                names.push(name.to_owned());
                block = tail;
            }
        }
        if !names.is_empty() {
            lists.push(names);
        }
    }
    if lists.len() < 3 {
        return Err(io::Error::other(format!(
            "Could not read install file lists from {}",
            path.display()
        )));
    }
    Ok(lists)
}

// export-build-inputs.py: def regular_file(path)
pub fn regular_file(root: &Path, path: &Path) -> io::Result<()> {
    let inspect = |result: io::Result<fs::Metadata>| match result {
        Ok(info) => Ok(Some(info)),
        Err(e)
            if matches!(
                e.raw_os_error().map(crate::peer_feed::errno_name),
                Some("ENOENT" | "ENOTDIR" | "EBADF" | "ELOOP")
            ) || e.kind() == io::ErrorKind::InvalidInput =>
        {
            Ok(None)
        }
        Err(e) => {
            let (code, message) = crate::mem_guard_common::io_error_parts(&e, Some(path));
            let class = crate::service::os_error_class(code).unwrap_or("OSError");
            Err(io::Error::other(format!("{class}: {message}")))
        }
    };
    if inspect(path.symlink_metadata())?.is_some_and(|m| m.is_symlink())
        || !inspect(path.metadata())?.is_some_and(|m| m.is_file())
    {
        let relative = path.strip_prefix(root).unwrap_or(path);
        return Err(io::Error::other(format!(
            "Missing or non-regular input: {}",
            relative.display()
        )));
    }
    Ok(())
}

// export-build-inputs.py: def sha256(path)
pub fn sha256(path: &Path) -> io::Result<String> {
    Ok(hash::hexdigest(&fs::read(path)?))
}

// export-build-inputs.py: def main()
fn windows_paths(root: &Path, folder: &str, recursive: bool) -> io::Result<Vec<String>> {
    let mut pending = vec![root.join(folder)];
    let mut paths = Vec::new();
    while let Some(directory) = pending.pop() {
        let Ok(entries) = fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if recursive {
                if path.is_symlink() || path.iter().any(|part| part == "__pycache__") {
                    continue;
                }
                if path.is_dir() {
                    pending.push(path);
                    continue;
                }
                if !path.is_file() {
                    continue;
                }
            } else if !entry.file_name().as_encoded_bytes().ends_with(b".py") {
                continue;
            }
            paths.push(path);
        }
    }
    paths.sort();
    paths
        .iter()
        .map(|path| {
            path.strip_prefix(root)
                .ok()
                .and_then(Path::to_str)
                .map(str::to_owned)
                .ok_or_else(|| io::Error::other("invalid input file name"))
        })
        .collect()
}

// export-build-inputs.py: def main()
fn rows(root: &Path) -> io::Result<Vec<(String, String)>> {
    let build = bash_resources(&root.join("build.sh"))?;
    let release = bash_resources(&root.join("package-release.sh"))?;
    if build != release {
        return Err(io::Error::other(
            "build.sh and package-release.sh resource lists differ",
        ));
    }
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    for name in build {
        if (name.starts_with("web/") || name.starts_with("jaryo/") || name == "usage-format.mjs")
            && seen.insert(name.clone())
        {
            let archived = format!("mac-web/{name}");
            rows.push((name, archived));
        }
    }
    if rows.is_empty() {
        return Err(io::Error::other(
            "No web or jaryo inputs in the resource list",
        ));
    }
    let quoted = ps_quoted_lists(&root.join("windows/install.ps1"))?;
    let mut windows = windows_paths(root, "windows/agiw_win", false)?;
    let [install, web, jaryo, extra, ..] = quoted.as_slice() else {
        return Err(io::Error::other("IndexError: list index out of range"));
    };
    windows.extend(install.iter().map(|name| format!("windows/{name}")));
    windows.extend(web.iter().map(|name| format!("web/{name}")));
    windows.extend(
        jaryo
            .iter()
            .map(|name| format!("jaryo/{}", name.replace('\\', "/"))),
    );
    windows.extend(extra.iter().cloned());
    windows.push("brand/windows/agiw.ico".into());
    windows.push("windows/install.ps1".into());
    windows.extend(windows_paths(root, "windows/tests", true)?);
    for name in windows {
        let archived = format!("windows-edition/{name}");
        if seen.insert(archived.clone()) {
            rows.push((name, archived));
        }
    }
    Ok(rows)
}

// export-build-inputs.py: def main()
fn copy_input(
    root: &Path,
    payload: &Path,
    source: &str,
    archived: &str,
    read: impl FnOnce(&Path) -> io::Result<Vec<u8>>,
) -> io::Result<String> {
    let path = root.join(posix_path::pure(source));
    regular_file(root, &path)?;
    let target = payload.join(posix_path::pure(archived));
    let parent = target.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(parent)?;
    let data = read(&path)?;
    if path.symlink_metadata()?.is_symlink() {
        return Err(io::Error::other(format!("Symlink refused: {source}")));
    }
    fs::write(&target, data)?;
    fs::set_permissions(&target, fs::Permissions::from_mode(0o644))?;
    let digest = sha256(&target)?;
    Ok(format!(
        "{digest}  {}  {archived}",
        target.metadata()?.len()
    ))
}

impl Exporter {
    // export-build-inputs.py: def main()
    pub fn new(names: OwnerNames, git: Box<dyn Fn() -> Command>) -> Self {
        Self { names, git }
    }

    // export-build-inputs.py: def git_text(*args)
    pub fn git_text(&self, root: &Path, args: &[&str]) -> io::Result<String> {
        let mut command = (self.git)();
        command.arg("-C").arg(root).args(args);
        let result = command.output()?;
        let stdout = utf8_decode(&result.stdout).map_err(io::Error::other)?;
        utf8_decode(&result.stderr).map_err(io::Error::other)?;
        if !result.status.success() {
            return Ok(String::new());
        }
        Ok(strip(&universal_newlines(&stdout)).to_owned())
    }

    // export-build-inputs.py: def main()
    pub fn export(
        &self,
        root: &Path,
        destination: &Path,
        read: impl Fn(&Path) -> io::Result<Vec<u8>>,
    ) -> io::Result<String> {
        if destination.exists() {
            return Err(io::Error::other(format!(
                "Refusing to replace {}",
                destination.display()
            )));
        }
        let rows = rows(root)?;
        let head = self.git_text(root, &["rev-parse", "HEAD"])?;
        let status = self.git_text(root, &["status", "--porcelain", "--untracked-files=normal"])?;
        let dirty = !status.is_empty();
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::create_dir(destination)?;
        let payload = destination.join("payload");
        let mut lines = Vec::new();
        for (source, archived) in rows {
            lines.push(copy_input(root, &payload, &source, &archived, &read)?);
        }
        lines.sort();
        fs::write(destination.join("manifest.sha256"), lines.join("\n") + "\n")?;
        let revision = if head.is_empty() {
            "not a git checkout"
        } else {
            &head
        };
        let state = if dirty { "yes" } else { "no" };
        fs::write(
            destination.join("PROVENANCE.txt"),
            format!("AGIW build-input bundle\nhead: {revision}\ndirty: {state}\n{NOTES}"),
        )?;
        if dirty {
            fs::write(destination.join("GIT-STATUS.txt"), status + "\n")?;
        }
        let archive = destination.join("agiw-build-inputs.tar");
        tar::write(destination, &archive, &self.names)?;
        let flag = if dirty { "True" } else { "False" };
        Ok(format!(
            "files {}\ndirty {flag}\nhead {head}\nsha256 {}  {}\n",
            lines.len(),
            sha256(&archive)?,
            archive.display()
        ))
    }

    // export-build-inputs.py: def main()
    pub fn main(&self, argv: &[String], root: &Path) -> (u8, String, String) {
        let name = posix_path::pure(argv.first().map_or(DEFAULT_DESTINATION, String::as_str));
        match self.export(root, Path::new(&name), |path| fs::read(path)) {
            Ok(out) => (0, out, String::new()),
            Err(error) => (1, String::new(), format!("{error}\n")),
        }
    }
}
