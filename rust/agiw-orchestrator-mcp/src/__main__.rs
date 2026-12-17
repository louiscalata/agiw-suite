use crate::cli::{self, Context, Inputs};
use std::io::Write;

// agiw/__main__.py: sys.exit(main()) from agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
pub fn main(
    argv: &[String],
    ctx: &Context<'_>,
    io: &mut impl Inputs,
    mut stdout: impl Write,
    mut stderr: impl Write,
) -> i32 {
    let result = cli::main(argv, ctx, io);
    stdout.write_all(result.stdout.as_bytes()).expect("stdout");
    stdout.flush().expect("flush stdout");
    stderr.write_all(result.stderr.as_bytes()).expect("stderr");
    result.code
}
