use std::ffi::OsString;
use std::fs::File;
use std::io;

// freeze_build_inputs.py: def open_input(name)
pub fn listdir(directory: &File) -> io::Result<Vec<OsString>> {
    crate::at::entries(directory, usize::MAX)
}
