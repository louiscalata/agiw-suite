use super::OwnerNames;
use crate::json::float_repr;
use crate::python_str::fsdecode;
use std::ffi::OsStr;
use std::fs::{self, File, Metadata};
use std::io::{self, Read, Seek, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

#[derive(Default)]
struct Header<'a> {
    path: &'a str,
    kind: u8,
    mode: u32,
    uid: u32,
    gid: u32,
    size: u64,
    mtime: u64,
    user: &'a [u8],
    group: &'a [u8],
}

// tarfile.py: def _create_pax_generic_header(cls, pax_headers, type, encoding)
fn record(pax: &mut Vec<u8>, key: &str, value: &[u8]) {
    let base = key.len() + value.len() + 3;
    let mut length = base + 1;
    loop {
        let next = base + length.to_string().len();
        if length == next {
            break;
        }
        length = next;
    }
    pax.extend_from_slice(format!("{length} {key}=").as_bytes());
    pax.extend_from_slice(value);
    pax.push(b'\n');
}

// tarfile.py: def stn(s, length, encoding, errors)
fn ascii(field: &mut [u8], value: &[u8]) {
    let text = fsdecode(OsStr::from_bytes(value));
    for (byte, code) in field.iter_mut().zip(text.codepoints()) {
        *byte = if code < 128 { code as u8 } else { b'?' };
    }
}

impl Header<'_> {
    // tarfile.py: def _create_header(info, format, encoding, errors)
    fn write(&self, file: &mut File) -> io::Result<()> {
        let mut block = [0u8; 512];
        ascii(&mut block[..100], self.path.as_bytes());
        write!(
            &mut block[100..148],
            "{:07o}\0{:07o}\0{:07o}\0{:011o}\0{:011o}\0",
            self.mode & 0o7777,
            self.uid,
            self.gid,
            self.size,
            self.mtime
        )?;
        block[148..156].fill(b' ');
        block[156] = self.kind;
        block[257..265].copy_from_slice(b"ustar\x0000");
        ascii(&mut block[265..297], self.user);
        ascii(&mut block[297..329], self.group);
        let sum: u32 = block.iter().map(|&b| u32::from(b)).sum();
        write!(&mut block[148..156], "{sum:06o}\0 ")?;
        file.write_all(&block)
    }

    // tarfile.py: def create_pax_header(self, info, encoding)
    fn write_pax(mut self, file: &mut File, time: f64) -> io::Result<()> {
        let mut pax = Vec::new();
        if std::str::from_utf8(self.user).is_err() || std::str::from_utf8(self.group).is_err() {
            record(&mut pax, "hdrcharset", b"BINARY");
        }
        for (key, value, length) in [
            ("path", self.path.as_bytes(), 100),
            ("uname", self.user, 32),
            ("gname", self.group, 32),
        ] {
            if !value.is_ascii() || value.len() > length {
                record(&mut pax, key, value);
            }
        }
        for (key, id) in [("uid", &mut self.uid), ("gid", &mut self.gid)] {
            if *id >= 1 << 21 {
                record(&mut pax, key, id.to_string().as_bytes());
                *id = 0;
            }
        }
        if self.size >= 1 << 33 {
            record(&mut pax, "size", self.size.to_string().as_bytes());
            self.size = 0;
        }
        let rounded = time.round_ties_even();
        if (0.0..(1u64 << 33) as f64).contains(&rounded) {
            self.mtime = rounded as u64;
        }
        record(&mut pax, "mtime", float_repr(time).as_bytes());
        Header {
            path: "././@PaxHeader",
            kind: b'x',
            size: pax.len() as u64,
            ..Header::default()
        }
        .write(file)?;
        file.write_all(&pax)?;
        pad(file, 512)?;
        self.write(file)
    }
}

// tarfile.py: def close(self)
fn pad(file: &mut File, boundary: u64) -> io::Result<()> {
    let remainder = file.stream_position()? % boundary;
    if remainder != 0 {
        file.write_all(&vec![0; (boundary - remainder) as usize])?;
    }
    Ok(())
}

// tarfile.py: def gettarinfo(self, name=None, arcname=None, fileobj=None)
fn add(
    file: &mut File,
    path: &Path,
    name: &str,
    meta: &Metadata,
    names: &OwnerNames,
) -> io::Result<()> {
    let (user, group) = names(meta.uid(), meta.gid())?;
    let directory = meta.is_dir();
    let size = if directory { 0 } else { meta.len() };
    let time = meta.mtime() as f64 + meta.mtime_nsec() as f64 / 1e9;
    let header = Header {
        path: name,
        kind: if directory { b'5' } else { b'0' },
        mode: meta.mode(),
        uid: meta.uid(),
        gid: meta.gid(),
        size,
        mtime: 0,
        user: user.as_bytes(),
        group: group.as_bytes(),
    };
    header.write_pax(file, time)?;
    if !directory {
        let input = File::open(path).map_err(|e| super::path_error(e, path))?;
        let copied = io::copy(&mut input.take(size), file)?;
        if copied != size {
            return Err(io::Error::other("unexpected end of data"));
        }
        pad(file, 512)?;
    }
    Ok(())
}

// export-build-inputs.py: def main()
pub(super) fn write(destination: &Path, archive: &Path, names: &OwnerNames) -> io::Result<()> {
    let mut file = File::create(archive).map_err(|e| super::path_error(e, archive))?;
    let mut pending = vec![
        destination.join("payload"),
        destination.join("manifest.sha256"),
        destination.join("PROVENANCE.txt"),
    ];
    while let Some(path) = pending.pop() {
        let meta = path
            .symlink_metadata()
            .map_err(|e| super::path_error(e, &path))?;
        let mut name = path
            .strip_prefix(destination)
            .ok()
            .and_then(Path::to_str)
            .ok_or(io::ErrorKind::InvalidData)?
            .to_owned();
        if meta.is_dir() {
            name.push('/');
        } else if !meta.is_file() {
            return Err(io::Error::other(format!(
                "Missing or non-regular input: {name}"
            )));
        }
        add(&mut file, &path, &name, &meta, names)?;
        if meta.is_dir() {
            let mut children = fs::read_dir(&path)
                .map_err(|e| super::path_error(e, &path))?
                .map(|entry| entry.map(|e| e.path()))
                .collect::<io::Result<Vec<_>>>()?;
            children.sort();
            pending.extend(children.into_iter().rev());
        }
    }
    file.write_all(&[0; 1024])?;
    pad(&mut file, 10240)?;
    agiw_posix_sys::peer_feed::finish_write(file)
}
