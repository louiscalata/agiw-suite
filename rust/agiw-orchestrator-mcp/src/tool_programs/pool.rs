use crate::free_pool_call::{self as pool, Credentials, Post, PrivateFile, Reply, Runtime};
use crate::https_curl::Curl;
use crate::json::Value;
use crate::python_str::fsencode;
use std::cell::OnceCell;
use std::fs::File;
use std::io::ErrorKind;
use std::path::Path;

pub struct FreePool<'a> {
    home: Option<&'a Path>,
    free: OnceCell<String>,
    environment: OnceCell<String>,
    configured: OnceCell<String>,
}

impl<'a> FreePool<'a> {
    // free_pool_call.py: def main(argv=None)
    pub fn new(home: Option<&'a Path>) -> Self {
        Self {
            home,
            free: OnceCell::new(),
            environment: OnceCell::new(),
            configured: OnceCell::new(),
        }
    }

    // free_pool_call.py: def _read_private_key_file(path)
    fn private_file<'b>(&self, name: &str, cell: &'b OnceCell<String>) -> PrivateFile<'b> {
        let Ok(expanded) = fsencode(&pool::expanduser(name, self.home)) else {
            return PrivateFile::Unreadable;
        };
        let path = Path::new(&expanded);
        let Some(name) = path.file_name() else {
            return PrivateFile::Unreadable;
        };
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let directory = match File::open(parent) {
            Ok(dir) => dir,
            Err(e) if e.kind() == ErrorKind::NotFound => return PrivateFile::Missing,
            Err(_) => return PrivateFile::Unreadable,
        };
        let mut storage = String::new();
        match PrivateFile::open_at(&directory, name, &mut storage) {
            PrivateFile::Present {
                regular,
                owner,
                mode,
                ..
            } => PrivateFile::Present {
                regular,
                owner,
                mode,
                contents: cell.get_or_init(|| storage),
            },
            PrivateFile::Missing => PrivateFile::Missing,
            PrivateFile::NoFollowRefused => PrivateFile::NoFollowRefused,
            PrivateFile::Unreadable => PrivateFile::Unreadable,
            PrivateFile::UnicodeDecodeError(_) => {
                PrivateFile::UnicodeDecodeError(cell.get_or_init(|| storage))
            }
        }
    }
}

impl Runtime for FreePool<'_> {
    // free_pool_call.py: def _free_pool_key(machine)
    fn credentials(&self, machine: &Value) -> Credentials<'_> {
        let mut input = Credentials {
            free_key: self
                .free
                .get_or_init(|| std::env::var("OPENAI_FREE_POOL_API_KEY").unwrap_or_default()),
            ..Credentials::default()
        };
        if crate::python_str::strip(input.free_key).is_empty() {
            let override_path = std::env::var("CODEX_API_FREE_POOL_ENV").ok();
            let path = override_path
                .as_deref()
                .filter(|v| !v.is_empty())
                .or_else(|| {
                    machine
                        .get("key_env_file")
                        .and_then(Value::as_str)
                        .filter(|v| !v.is_empty())
                })
                .unwrap_or(pool::DEFAULT_KEY_ENV_PATH);
            input.environment = self.private_file(path, &self.environment);
            if matches!(pool::free_pool_key(&input), Ok(None)) {
                if let Some(path) = machine
                    .get("key_file")
                    .and_then(Value::as_str)
                    .filter(|v| !v.is_empty())
                {
                    input.configured = self.private_file(path, &self.configured);
                }
                input.paid_present = matches!(pool::free_pool_key(&input), Ok(None))
                    && std::env::var("OPENAI_API_KEY")
                        .is_ok_and(|v| !crate::python_str::strip(&v).is_empty());
            }
        }
        input
    }

    // free_pool_call.py: def post(machine, model_id, prompt, max_out, timeout, effort=None)
    fn send(&mut self, request: Post<'_>) -> Reply {
        Curl::system().pool(request)
    }
}
