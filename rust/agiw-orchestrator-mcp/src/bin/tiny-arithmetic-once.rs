use agiw_orchestrator_mcp::once_common::{self, Program};
use std::process::ExitCode;

// tiny-arithmetic-once.py: def main()
fn main() -> ExitCode {
    once_common::main(Program::Arithmetic)
}
