use crate::suite_oracle::oracle_io;
use std::path::Path;
use std::process::Command;

const FRAGMENT: &str = include_str!("../agiw_program.pyfragment");
const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
pub fn python(mode: &str) -> Command {
    let mut command = Command::new(oracle_io::python());
    command.args(["-I", "-B", "-c", FRAGMENT, ROOT, mode]);
    command
}

// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
pub fn isolate(command: &mut Command, home: &Path) {
    command
        .env_clear()
        .env("HOME", home)
        .env("TMPDIR", home)
        .env("PATH", home.join("bin"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_STATE_HOME", home.join("state"))
        .current_dir(home);
}
