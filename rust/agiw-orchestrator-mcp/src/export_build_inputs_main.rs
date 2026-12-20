use agiw_orchestrator_mcp::{checkout, export_build_inputs::Exporter, tool_programs};
use std::process::ExitCode;

// export-build-inputs.py: def main()
fn main() -> ExitCode {
    let Ok(argv) = tool_programs::argv() else {
        return tool_programs::finish(1, "", "non-UTF-8 argument\n");
    };
    let executable = match std::env::current_exe().and_then(|path| path.canonicalize()) {
        Ok(path) => path,
        Err(error) => return tool_programs::finish(1, "", &format!("{error}\n")),
    };
    let Some(root) = executable.parent().and_then(checkout::find_checkout) else {
        return tool_programs::finish(1, "", "AGIW checkout not found\n");
    };
    let exporter = Exporter::new(
        Box::new(|_, _| (String::new(), String::new())),
        Box::new(|| std::process::Command::new("git")),
    );
    let (code, out, err) = exporter.main(&argv, root);
    tool_programs::finish(code, &out, &err)
}
