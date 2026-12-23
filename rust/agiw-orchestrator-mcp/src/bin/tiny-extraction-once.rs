use agiw_orchestrator_mcp::once_common::{self, Program};
use std::process::ExitCode;

// tiny-extraction-once.py: def main()
fn main() -> ExitCode {
    once_common::main(Program::Extraction)
}
