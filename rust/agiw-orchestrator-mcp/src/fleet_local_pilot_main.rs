use agiw_orchestrator_mcp::{fleet_local_pilot, tool_programs};
use std::process::ExitCode;
use std::time::SystemTime;

// fleet_local_pilot.py: def main()
fn main() -> ExitCode {
    let Ok(argv) = tool_programs::argv() else {
        return ExitCode::from(2);
    };
    let columns = std::env::var("COLUMNS").ok();
    let checkout = match tool_programs::checkout_root() {
        Ok(root) => root,
        Err(exit) => return exit,
    };
    let root = checkout.join("preview-pilot");
    let env = tool_programs::pilot_env();
    let now = || agiw_orchestrator_mcp::civil_time::unix_nanos(SystemTime::now());
    let mut pilot = fleet_local_pilot::Pilot {
        checkout: &checkout,
        root: &root,
        env: &env,
        windows: false,
        run: &mut tool_programs::run_pilot,
        getter: &mut tool_programs::metadata,
        clock: &|| now() as f64 / 1_000_000_000.0,
        time_ns: &now,
        node_versions: Default::default(),
    };
    tool_programs::finish_pilot(fleet_local_pilot::main(
        &mut pilot,
        &argv,
        "fleet_local_pilot.py",
        columns.as_deref(),
    ))
}
