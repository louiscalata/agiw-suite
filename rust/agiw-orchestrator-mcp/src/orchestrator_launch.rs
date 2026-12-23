use crate::free_pool_lane::{resolve_free_pool_call, PoolRefused, CALL_ENV};
use crate::json::PyStr;
use crate::orchestrator::PYTHON;
use crate::process::Outcome;
use crate::python_str::fsdecode;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub type PoolRunner = fn(&[OsString], Option<&Path>, &[(OsString, OsString)], Duration) -> Outcome;

pub struct PoolLaunch {
    pub executable: Option<PathBuf>,
    pub run: PoolRunner,
}

impl Default for PoolLaunch {
    // agiw/free_pool_lane.py: def resolve_free_pool_call(configured=None, env=None)
    fn default() -> Self {
        Self {
            executable: std::env::current_exe().ok(),
            run: crate::process::run_os,
        }
    }
}

impl PoolLaunch {
    // agiw/free_pool_lane.py: def resolve_free_pool_call(configured=None, env=None)
    fn neighbour(&self) -> Option<PathBuf> {
        let executable = self.executable.as_deref()?.canonicalize().ok()?;
        let path = executable.parent()?.join("free-pool-call");
        let info = path.symlink_metadata().ok()?;
        (info.is_file() && agiw_posix_sys::access_executable(&path)).then_some(path)
    }

    // agiw/free_pool_lane.py: def resolve_free_pool_call(configured=None, env=None)
    pub(crate) fn command(
        &self,
        configured: Option<&PyStr>,
    ) -> Result<Option<Vec<OsString>>, PoolRefused> {
        let selected = configured
            .cloned()
            .or_else(|| std::env::var_os(CALL_ENV).as_deref().map(fsdecode))
            .unwrap_or_default();
        if selected.strip().is_empty() {
            if let Some(binary) = self.neighbour() {
                return Ok(Some(vec![binary.into_os_string()]));
            }
        }
        Ok(resolve_free_pool_call(Some(&selected))?
            .map(|script| vec![PYTHON.into(), script.into_os_string()]))
    }
}
