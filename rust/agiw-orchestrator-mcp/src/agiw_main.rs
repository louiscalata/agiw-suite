use agiw_orchestrator_mcp::agiw_program;

// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
fn main() -> std::process::ExitCode {
    agiw_program::main(Box::new(agiw_posix_sys::gap_tcp_probe::tcp_probe_socket))
}
