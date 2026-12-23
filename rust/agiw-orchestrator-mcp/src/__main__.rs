use crate::cli::{self, Context, Inputs};
use std::io::Write;

// agiw/__main__.py: sys.exit(main()) from agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
pub fn main(
    argv: &[String],
    ctx: &Context<'_>,
    io: &mut impl Inputs,
    stdout: impl Write,
    stderr: impl Write,
) -> cli::Result<i32> {
    cli::main_with_writers(argv, ctx, io, stdout, stderr)
}
