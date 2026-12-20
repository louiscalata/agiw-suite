use agiw_orchestrator_mcp::{
    argparse::Parsed, checkout, fleet_local_pilot, free_pool_call::utc_now, tool_programs,
};
use std::process::ExitCode;

// fleet_local_pilot.py: def main()
fn main() -> ExitCode {
    let Ok(argv) = tool_programs::argv() else {
        return ExitCode::from(2);
    };
    let columns = std::env::var("COLUMNS").ok();
    let checkout = checkout::checkout_root(std::env::current_exe());
    let root = checkout.join("preview-pilot");
    let env = tool_programs::pilot_env();
    let mut pilot = fleet_local_pilot::Pilot {
        checkout: &checkout,
        root: &root,
        env: &env,
        windows: false,
        run: &mut tool_programs::run_pilot,
        getter: &mut tool_programs::metadata,
        clock: &|| utc_now().as_secs_f64(),
        time_ns: &|| utc_now().as_nanos(),
        node_versions: Default::default(),
    };
    match fleet_local_pilot::main(
        &mut pilot,
        &argv,
        "fleet_local_pilot.py",
        columns.as_deref(),
    ) {
        Parsed::Exit {
            code,
            stdout,
            stderr,
        } => tool_programs::finish(code, &stdout, &stderr),
        Parsed::Namespace(_) => ExitCode::FAILURE,
    }
}
