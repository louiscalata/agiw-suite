use std::ffi::{c_char, CStr, CString, OsStr};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command};

extern "C" {
    // POSIX.1-2017, unistd.h: int execv(const char *path, char *const argv[])
    fn execv(path: *const c_char, argv: *const *const c_char) -> i32;
    // POSIX.1-2017, unistd.h: int execve(const char *path, char *const argv[], char *const envp[])
    fn execve(path: *const c_char, argv: *const *const c_char, envp: *const *const c_char) -> i32;
}

struct StringArray {
    _strings: Vec<CString>,
    pointers: Vec<*const c_char>,
}

unsafe impl Send for StringArray {}
unsafe impl Sync for StringArray {}

impl StringArray {
    // CPython 3.13, Modules/_posixsubprocess.c: _PySequence_BytesToCharpArray
    fn new(strings: Vec<CString>) -> Self {
        let mut pointers: Vec<_> = strings.iter().map(|arg| arg.as_ptr()).collect();
        pointers.push(std::ptr::null());
        Self {
            _strings: strings,
            pointers,
        }
    }

    // CPython 3.13, Modules/_posixsubprocess.c: child_exec
    fn inherit(&self, path: &CStr) -> io::Error {
        unsafe { execv(path.as_ptr(), self.pointers.as_ptr()) };
        io::Error::last_os_error()
    }

    // CPython 3.13, Modules/_posixsubprocess.c: child_exec
    fn replace(&self, path: &CStr, env: &Self) -> io::Error {
        unsafe { execve(path.as_ptr(), self.pointers.as_ptr(), env.pointers.as_ptr()) };
        io::Error::last_os_error()
    }

    // CPython 3.13, Modules/_posixsubprocess.c: child_exec
    fn execute(&self, paths: &[CString], env: Option<&Self>) -> io::Result<()> {
        let mut saved = None;
        let mut last = 2;
        for path in paths {
            let error = match env {
                Some(env) => self.replace(path, env),
                None => self.inherit(path),
            };
            last = error.raw_os_error().unwrap_or(2);
            if !matches!(last, 2 | 20) && saved.is_none() {
                saved = Some(last);
            }
        }
        Err(io::Error::from_raw_os_error(saved.unwrap_or(last)))
    }
}

// CPython 3.13, Modules/_posixsubprocess.c: _PySequence_BytesToCharpArray
fn encoded(value: &OsStr) -> io::Result<CString> {
    CString::new(value.as_bytes()).map_err(|_| io::ErrorKind::InvalidInput.into())
}

// CPython 3.13, Lib/subprocess.py: def _execute_child(self, args, executable, preexec_fn, close_fds, pass_fds, cwd, env, *args)
fn environment<'a>(
    variables: impl Iterator<Item = (&'a OsStr, Option<&'a OsStr>)>,
) -> io::Result<StringArray> {
    let mut entries = Vec::new();
    let mut indices = std::collections::HashMap::new();
    for (key, value) in variables {
        if let Some(value) = value {
            if key.as_bytes().contains(&b'=') {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            let mut entry = key.to_owned();
            entry.push("=");
            entry.push(value);
            let entry = encoded(&entry)?;
            if let Some(&index) = indices.get(key) {
                entries[index] = entry;
            } else {
                indices.insert(key, entries.len());
                entries.push(entry);
            }
        }
    }
    Ok(StringArray::new(entries))
}

// CPython 3.13, Modules/_posixsubprocess.c: subprocess_fork_exec_impl
pub fn spawn(command: Command, candidates: &[PathBuf], inherit_env: bool) -> io::Result<Child> {
    spawn_keeping(command, candidates, inherit_env, None)
}

// CPython 3.13, Lib/subprocess.py: def _execute_child(..., pass_fds)
pub fn spawn_keeping(
    command: Command,
    candidates: &[PathBuf],
    inherit_env: bool,
    keep: Option<i32>,
) -> io::Result<Child> {
    let env = (!inherit_env)
        .then(|| environment(command.get_envs()))
        .transpose()?;
    spawn_with(command, candidates, env, super::close_fds, keep)
}

// CPython 3.13, Lib/subprocess.py: def _execute_child(self, args, executable, preexec_fn, close_fds, pass_fds, cwd, env, *args)
pub fn spawn_ordered<T: AsRef<OsStr>>(
    command: Command,
    candidates: &[PathBuf],
    env: &[(T, T)],
) -> io::Result<Child> {
    spawn_ordered_keeping(command, candidates, env, None)
}

// CPython 3.13, Lib/subprocess.py: def _execute_child(..., pass_fds)
pub fn spawn_ordered_keeping<T: AsRef<OsStr>>(
    command: Command,
    candidates: &[PathBuf],
    env: &[(T, T)],
    keep: Option<i32>,
) -> io::Result<Child> {
    let env = environment(env.iter().map(|(k, v)| (k.as_ref(), Some(v.as_ref()))))?;
    spawn_with(command, candidates, Some(env), super::close_fds, keep)
}

// CPython 3.13, Modules/_posixsubprocess.c: child_exec
pub fn spawn_in_new_session(
    command: Command,
    candidates: &[PathBuf],
    inherit_env: bool,
) -> io::Result<Child> {
    let env = (!inherit_env)
        .then(|| environment(command.get_envs()))
        .transpose()?;
    spawn_with(command, candidates, env, super::start_new_session, None)
}

// CPython 3.13, Modules/_posixsubprocess.c: subprocess_fork_exec_impl
fn spawn_with(
    mut command: Command,
    candidates: &[PathBuf],
    env: Option<StringArray>,
    prepare: fn(&mut Command) -> io::Result<()>,
    keep: Option<i32>,
) -> io::Result<Child> {
    let paths = candidates
        .iter()
        .map(|p| encoded(p.as_os_str()))
        .collect::<io::Result<Vec<_>>>()?;
    let args = std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(encoded)
        .collect::<io::Result<_>>()?;
    let argv = StringArray::new(args);
    prepare(&mut command)?;
    if let Some(fd) = keep.filter(|fd| *fd >= 3) {
        unsafe { command.pre_exec(move || super::keep_inheritable(fd)) };
    }
    unsafe { command.pre_exec(move || argv.execute(&paths, env.as_ref())) };
    command.spawn()
}

// CPython 3.13, Modules/_posixsubprocess.c: _close_open_fds
pub fn spawn_closed(command: &mut Command) -> io::Result<Child> {
    super::close_fds(command)?;
    command.spawn()
}
