use std::io;
use std::path::Path;
use std::process::Command;

/// Copies a program with `cp`. A write handle in this process can leak into a
/// child another test is starting, and Linux then refuses to run the copy.
pub fn copy_program(from: impl AsRef<Path>, to: &Path) -> io::Result<()> {
    let status = Command::new("/bin/cp")
        .arg(from.as_ref())
        .arg(to)
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("cp: {status}")))
    }
}
