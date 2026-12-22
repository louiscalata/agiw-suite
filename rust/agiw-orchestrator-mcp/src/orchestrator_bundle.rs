use crate::fleet::{io_error_code, ROUTER_CONFIG};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

// agiw/orchestrator_mcp.py: def _machines(self)
pub(crate) fn contents(start: &Path) -> Option<&Path> {
    if !start.ends_with("Contents/MacOS") {
        return None;
    }
    let contents = start.parent()?;
    let app = contents
        .parent()?
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("app"));
    let present = |name: &str| !matches!(contents.join(name).symlink_metadata(), Err(e) if e.kind() == ErrorKind::NotFound);
    (app || present("Resources") || present("Info.plist")).then_some(contents)
}

// agiw/fleet_local_pilot.py: def lane_defaults(worker_id, path=None)
pub(crate) fn router_root(contents: &Path) -> Result<Option<PathBuf>, &'static str> {
    let io_code = |e: std::io::Error| io_error_code(e.kind()).unwrap_or("OSERROR");
    let mut path = contents.to_path_buf();
    for component in &Path::new("Resources").join(ROUTER_CONFIG) {
        path.push(component);
        let info = match path.symlink_metadata() {
            Ok(info) => info,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_code(e)),
        };
        if info.is_symlink() && !path.canonicalize().map_err(io_code)?.starts_with(contents) {
            return Err("VALUEERROR");
        }
    }
    let info = path.metadata().map_err(io_code)?;
    if info.is_dir() {
        return Err("ISADIRECTORYERROR");
    }
    if !info.is_file() {
        return Err("VALUEERROR");
    }
    Ok(Some(contents.join("Resources")))
}
