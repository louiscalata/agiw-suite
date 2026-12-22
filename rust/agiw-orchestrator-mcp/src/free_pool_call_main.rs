use agiw_orchestrator_mcp::{free_pool_call, tool_programs};
use std::path::PathBuf;
use std::process::ExitCode;

// free_pool_call.py: def main(argv=None)
fn main() -> ExitCode {
    let argv: Vec<_> = std::env::args_os().skip(1).collect();
    let columns = std::env::var("COLUMNS").ok();
    let here = match tool_programs::checkout_root() {
        Ok(root) => root.join("agiw"),
        Err(exit) => return exit,
    };
    let home = std::env::home_dir();
    let path = |name, file: &str| {
        std::env::var_os(name)
            .filter(|value| !value.is_empty())
            .map_or_else(|| here.join(file), PathBuf::from)
    };
    let settings = free_pool_call::Settings {
        prog: "free_pool_call.py",
        columns: columns.as_deref(),
        here: &here.to_string_lossy(),
        home: home.as_deref(),
        routing: &path("AGIW_FREE_POOL_ROUTING", "free_pool_routing.json"),
        machine: &path("AGIW_FREE_POOL_MACHINE", "free_pool_machine.json"),
    };
    let mut runtime = tool_programs::FreePool::new(settings.home);
    match free_pool_call::main_with_refusal(&argv, &settings, &mut runtime) {
        Ok((exit, Some(reason))) => {
            tool_programs::finish_pool_output(exit.code, &exit.stdout, Some(reason))
        }
        Ok((exit, _)) if !exit.stderr.is_empty() => tool_programs::finish_pool_usage(&exit.stderr),
        Ok((exit, _)) => tool_programs::finish_buffered(exit.code, &exit.stdout, ""),
        Err(error) => {
            let message = error.message.as_str().unwrap_or(error.code);
            let class = if error.class == "TYPEERROR" {
                "TypeError"
            } else {
                "OverflowError"
            };
            let stderr = format!("Traceback (most recent call last):\n{class}: {message}\n");
            tool_programs::finish_buffered(error.exit_code, "", &stderr)
        }
    }
}
