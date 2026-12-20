use super::{AdapterError, AdapterResult};
use crate::eci_tuning;
use crate::inference_collect::TimedStream;
use std::io::{self, ErrorKind, Read};
use std::os::unix::fs::FileTypeExt;
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

// eci_fast_check.py: def load(path)
pub(super) fn read_text(path: &Path) -> AdapterResult<String> {
    if !path.metadata().is_ok_and(|info| info.file_type().is_fifo()) {
        return Ok(eci_tuning::read_text(path, true)?);
    }
    let path = path.to_owned();
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new().spawn(move || {
        let _ = tx.send(eci_tuning::read_text(&path, true));
    })?;
    while !agiw_posix_sys::interrupted() {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(result) => return Ok(result?),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(AdapterError::new("OSError", "FIFO reader stopped"));
            }
        }
    }
    Err(AdapterError::new("KeyboardInterrupt", ""))
}

pub(super) struct Reader(pub(super) TimedStream);

impl Read for Reader {
    // eci_fast_check_adapter.py: def request(self, method, path, payload=None, *, optional=False, array=False)
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let deadline = self.0.deadline;
        loop {
            if agiw_posix_sys::interrupted() {
                return Err(io::Error::other("KeyboardInterrupt"));
            }
            self.0.deadline = deadline.min(Instant::now() + Duration::from_millis(50));
            let result = self.0.read(buf);
            self.0.deadline = deadline;
            match result {
                Err(e)
                    if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)
                        && Instant::now() < deadline =>
                {
                    continue
                }
                other => return other,
            }
        }
    }
}
