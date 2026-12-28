mod owners;
mod tar;

use crate::mem_guard_common::{filename, os_error};
use crate::python_str::{strip, universal_newlines, utf8_decode};
use crate::{posix_path, sha256 as hash, urandom};
use agiw_posix_sys::{at, openat_read, peer_feed};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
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

// CPython 3.13, Objects/exceptions.c: OSError_str(self)
fn path_error(error: io::Error, path: &Path) -> io::Error {
    file_error(error, Some(path), None)
}

// CPython 3.13, Objects/exceptions.c: OSError_str(self)
pub(crate) fn file_error(
    error: io::Error,
    path: Option<&Path>,
    target: Option<&Path>,
) -> io::Error {
    if error.raw_os_error().is_none() {
        return error;
    }
    let detail = os_error(&error, path.map(filename), target.map(filename));
    io::Error::other(format!("{}: {}", detail.os_error_class(), detail.text()))
}

// export-build-inputs.py: def main()
fn same_entry(parent: &fs::File, name: &OsStr, id: (u64, u64)) -> io::Result<bool> {
    match peer_feed::stat_at(parent, name) {
        Ok(meta) => Ok((meta.dev, meta.ino) == id),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn identity(file: &fs::File) -> io::Result<(u64, u64)> {
    let meta = file.metadata()?;
    Ok((meta.dev(), meta.ino()))
}

struct Staging {
    dirs: HashMap<PathBuf, fs::File>,
    entries: BTreeMap<PathBuf, (u64, u64)>,
}

impl Staging {
    fn new(directory: fs::File) -> Self {
        Self {
            dirs: HashMap::from([(PathBuf::new(), directory)]),
            entries: BTreeMap::new(),
        }
    }

    fn parent(&self, path: &Path) -> io::Result<&fs::File> {
        path.parent()
            .and_then(|p| self.dirs.get(p))
            .ok_or(io::ErrorKind::InvalidInput.into())
    }

    fn mkdirs(&mut self, path: &Path) -> io::Result<()> {
        let mut current = PathBuf::new();
        for component in path.components() {
            let Component::Normal(name) = component else {
                return Err(io::ErrorKind::InvalidInput.into());
            };
            current.push(name);
            if !self.dirs.contains_key(&current) {
                let parent = self.parent(&current)?;
                peer_feed::mkdir_at_mode(parent, name, 0o777)?;
                let dir = openat_read(parent, name, true)?;
                self.entries.insert(current.clone(), identity(&dir)?);
                self.dirs.insert(current.clone(), dir);
            }
        }
        Ok(())
    }

    fn create(&mut self, path: &Path) -> io::Result<fs::File> {
        let file = peer_feed::create_at_mode(
            self.parent(path)?,
            path.file_name().ok_or(io::ErrorKind::InvalidInput)?,
            0o666,
        )?;
        self.entries.insert(path.to_owned(), identity(&file)?);
        Ok(file)
    }

    fn open(&self, path: &Path) -> io::Result<fs::File> {
        let file = openat_read(
            self.parent(path)?,
            path.file_name().ok_or(io::ErrorKind::InvalidInput)?,
            self.dirs.contains_key(path),
        )?;
        if self.entries.get(path) != Some(&identity(&file)?) {
            return Err(io::Error::other("Staged file changed"));
        }
        Ok(file)
    }

    fn write_file(
        &mut self,
        path: &Path,
        data: impl AsRef<[u8]>,
        mode: Option<u32>,
    ) -> io::Result<()> {
        let mut file = self.create(path)?;
        file.write_all(data.as_ref())
            .map_err(|e| file_error(e, None, None))?;
        if let Some(mode) = mode {
            file.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        peer_feed::finish_write(file).map_err(|e| file_error(e, None, None))
    }

    fn verify(&self) -> io::Result<()> {
        for (path, &id) in &self.entries {
            if !same_entry(self.parent(path)?, path.file_name().unwrap(), id)? {
                return Err(io::Error::other("Staging directory changed"));
            }
        }
        Ok(())
    }

    fn cleanup(&self) -> io::Result<()> {
        for (path, &id) in self.entries.iter().rev() {
            let parent = self.parent(path)?;
            let name = path.file_name().unwrap();
            if same_entry(parent, name, id)? {
                if self.dirs.contains_key(path) {
                    let _ = at::rmdir_at(parent, name);
                } else {
                    at::unlink_at(parent, name)?;
                }
            }
        }
        Ok(())
    }
}

// export-build-inputs.py: def bash_resources(path)
fn read_text(path: &Path) -> io::Result<String> {
    let bytes = fs::read(path).map_err(|e| path_error(e, path))?;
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
    hash::hexdigest_reader(fs::File::open(path)?)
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
    staging: &mut Staging,
    source: &str,
    archived: &str,
    read: impl FnOnce(&Path) -> io::Result<Vec<u8>>,
) -> io::Result<String> {
    let path = root.join(posix_path::pure(source));
    regular_file(root, &path)?;
    let target = Path::new("payload").join(posix_path::pure(archived));
    let parent = target.parent().ok_or(io::ErrorKind::InvalidInput)?;
    staging.mkdirs(parent)?;
    let data = read(&path).map_err(|e| path_error(e, &path))?;
    if path
        .symlink_metadata()
        .map_err(|e| path_error(e, &path))?
        .is_symlink()
    {
        return Err(io::Error::other(format!("Symlink refused: {source}")));
    }
    staging.write_file(&target, &data, Some(0o644))?;
    Ok(format!(
        "{}  {}  {archived}",
        hash::hexdigest(&data),
        data.len()
    ))
}

fn read_input(root: &fs::File, relative: &Path) -> io::Result<Vec<u8>> {
    let mut file = root.try_clone()?;
    let mut parts = relative.components().peekable();
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        file = openat_read(&file, name, parts.peek().is_some())?;
    }
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

// export-build-inputs.py: def main()
fn require_absent(destination: &Path) -> io::Result<()> {
    // CPython 3.13 pathlib._abc.Path.exists suppresses only these stat errors.
    match destination.metadata() {
        Ok(_) => Err(io::Error::other(format!(
            "Refusing to replace {}",
            destination.display()
        ))),
        Err(e)
            if matches!(
                e.raw_os_error().map(crate::peer_feed::errno_name),
                Some("ENOENT" | "ENOTDIR" | "EBADF" | "ELOOP")
            ) =>
        {
            Ok(())
        }
        Err(e) => Err(path_error(e, destination)),
    }
}

// export-build-inputs.py: def main()
pub(crate) fn publish_bundle(
    parent: &fs::File,
    staging: &OsStr,
    destination: &Path,
) -> io::Result<()> {
    let target = destination;
    let name = destination.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    at::rename_no_replace_at(parent, staging, name).map_err(|mut e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            // Path.exists() misses a dangling symlink. Directory rename would
            // return ENOTDIR; never retry with a replacing rename to discover it.
            if !target.is_symlink() || target.exists() {
                return io::Error::other(format!("Refusing to replace {}", destination.display()));
            }
            const ENOTDIR: i32 = 20;
            e = io::Error::from_raw_os_error(ENOTDIR);
        }
        let name = destination.with_file_name(staging);
        let display = posix_path::absolute_path(&name).unwrap_or(name);
        file_error(e, Some(&display), Some(destination))
    })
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
        let result = command
            .output()
            .map_err(|e| path_error(e, Path::new("git")))?;
        let decode = |bytes: &[u8]| {
            utf8_decode(bytes)
                .map(|s| universal_newlines(&s))
                .map_err(|e| io::Error::other(format!("UnicodeDecodeError: {e}")))
        };
        let stdout = decode(&result.stdout)?;
        let stderr = decode(&result.stderr)?;
        if !result.status.success() {
            let detail = strip(if stderr.is_empty() { &stdout } else { &stderr });
            return Err(io::Error::other(if detail.is_empty() {
                format!("git {} failed", args.join(" "))
            } else {
                detail.to_owned()
            }));
        }
        Ok(strip(&stdout).to_owned())
    }

    // export-build-inputs.py: def main()
    pub fn export(
        &self,
        root: &Path,
        destination: &Path,
        read: impl Fn(&Path) -> io::Result<Vec<u8>>,
    ) -> io::Result<String> {
        require_absent(destination)?;
        let rows = rows(root)?;
        let head = self.git_text(root, &["rev-parse", "HEAD"])?;
        let status = self.git_text(root, &["status", "--porcelain", "--untracked-files=normal"])?;
        let parent = destination
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(parent).map_err(|e| path_error(e, parent))?;
        let parent_fd = fs::File::options()
            .read(true)
            .custom_flags(agiw_posix_sys::O_DIRECTORY)
            .open(parent)
            .map_err(|e| path_error(e, parent))?;
        let prefix = format!(
            ".{}.",
            destination
                .file_name()
                .ok_or(io::ErrorKind::InvalidInput)?
                .to_string_lossy()
        );
        let (path, ()) = urandom::temporary(parent, &prefix, 20, |p| {
            peer_feed::mkdir_at(&parent_fd, p.file_name().unwrap())
        })
        .map_err(|error| match error {
            urandom::TempError::Entropy(e) => file_error(e, None, None),
            urandom::TempError::Create(path, e) => path_error(e, &path),
            urandom::TempError::Exhausted => {
                io::Error::other("No usable temporary directory name found")
            }
        })?;
        let name = path.file_name().unwrap();
        let directory = openat_read(&parent_fd, name, true).map_err(|e| path_error(e, &path))?;
        let opened = identity(&directory)?;
        let mut staging = Staging::new(directory);
        let verify = || {
            if same_entry(&parent_fd, name, opened)? {
                Ok(())
            } else {
                Err(io::Error::other("Staging directory changed"))
            }
        };
        let result = (|| -> io::Result<String> {
            let digest = self.write_bundle(root, &mut staging, &rows, &head, &status, |path| {
                let bytes = read(path)?;
                verify()?;
                Ok(bytes)
            })?;
            let current = parent.metadata().map_err(|e| path_error(e, parent))?;
            if (current.dev(), current.ino()) != identity(&parent_fd)? {
                return Err(io::Error::other("Destination parent changed"));
            }
            require_absent(destination)?;
            staging.verify()?;
            verify()?;
            publish_bundle(&parent_fd, name, destination)?;
            Ok(digest)
        })();
        if result.is_err() && same_entry(&parent_fd, name, opened)? {
            staging.cleanup()?;
            if same_entry(&parent_fd, name, opened)? {
                let _ = at::rmdir_at(&parent_fd, name);
            }
        }
        let digest = result?;
        let flag = if status.is_empty() { "False" } else { "True" };
        let archive = destination.join("agiw-build-inputs.tar");
        Ok(format!(
            "files {}\ndirty {flag}\nhead {head}\nsha256 {digest}  {}\n",
            rows.len(),
            archive.display()
        ))
    }

    // export-build-inputs.py: def main()
    fn write_bundle(
        &self,
        root: &Path,
        staging: &mut Staging,
        rows: &[(String, String)],
        head: &str,
        status: &str,
        read: impl Fn(&Path) -> io::Result<Vec<u8>>,
    ) -> io::Result<String> {
        let mut lines = Vec::new();
        for (source, archived) in rows {
            lines.push(copy_input(root, staging, source, archived, &read)?);
        }
        lines.sort();
        staging.write_file(Path::new("manifest.sha256"), lines.join("\n") + "\n", None)?;
        let revision = if head.is_empty() {
            "not a git checkout"
        } else {
            head
        };
        let dirty = !status.is_empty();
        let state = if dirty { "yes" } else { "no" };
        staging.write_file(
            Path::new("PROVENANCE.txt"),
            format!("AGIW build-input bundle\nhead: {revision}\ndirty: {state}\n{NOTES}"),
            None,
        )?;
        if dirty {
            staging.write_file(Path::new("GIT-STATUS.txt"), format!("{status}\n"), None)?;
        }
        let archive = Path::new("agiw-build-inputs.tar");
        tar::write(staging, archive, &self.names).map_err(|e| file_error(e, None, None))?;
        hash::hexdigest_reader(staging.open(archive)?)
    }

    // export-build-inputs.py: def main()
    pub fn main(&self, argv: &[String], root: &Path) -> (u8, String, String) {
        let name = posix_path::pure(argv.first().map_or(DEFAULT_DESTINATION, String::as_str));
        let directory = fs::File::open(root);
        match self.export(root, Path::new(&name), |path| {
            let directory = directory.as_ref().map_err(|e| io::Error::from(e.kind()))?;
            read_input(
                directory,
                path.strip_prefix(root)
                    .map_err(|_| io::ErrorKind::InvalidInput)?,
            )
        }) {
            Ok(out) => (0, out, String::new()),
            Err(error) => (1, String::new(), format!("{error}\n")),
        }
    }
}
