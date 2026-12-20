use crate::{posix_path, python_str, sha256};
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::Path;

const SCRIPT: &str = "scripts/appstore-distribution.sh";
pub const REQUIRED: [&str; 10] = [
    "Packages/AgiwCore/Tests/AgiwCoreTests/Fixtures/DemoGolden/demo-idle.json",
    "Packages/AgiwCore/Tests/AgiwCoreTests/Fixtures/DemoGolden/demo-generating.json",
    "Packages/AgiwCore/Tests/AgiwCoreTests/Fixtures/DemoGolden/demo-memory-watch.json",
    "Packages/AgiwCore/Tests/AgiwCoreTests/Fixtures/DemoGolden/demo-recovering.json",
    SCRIPT,
    "scripts/check-web-edition.sh",
    "scripts/web-edition/test_web_edition.mjs",
    "scripts/web-edition/feature-denylist.txt",
    "scripts/web-edition/engine.mjs",
    "RUNTIME-MANIFEST.sha256",
];
pub const FORBIDDEN: [&str; 2] = [
    "VendorRuntime/NisiNode",
    "App/Resources/node-runtime/bin/node",
];

struct Member<'a> {
    name: String,
    kind: u8,
    link: String,
    data: &'a [u8],
}

// check-wrapper-archive.py: def names_of(archive)
fn field(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

// check-wrapper-archive.py: def names_of(archive)
pub(crate) fn number(bytes: &[u8]) -> io::Result<usize> {
    if let [0x80, digits @ ..] = bytes {
        return digits.iter().try_fold(0usize, |n, &b| {
            n.checked_mul(256)
                .and_then(|v| v.checked_add(b.into()))
                .ok_or_else(|| io::Error::other("tar number out of range"))
        });
    }
    let text = field(bytes);
    if text.trim().is_empty() {
        return Ok(0);
    }
    usize::from_str_radix(text.trim(), 8).map_err(|_| io::Error::other("invalid tar header"))
}

// tarfile.py: def calc_chksums(buf)
pub(crate) fn checksums(header: &[u8; 512]) -> (usize, isize) {
    let fields = header[..148].iter().chain(&header[156..]);
    let unsigned = 256 + fields.clone().map(|&b| b as usize).sum::<usize>();
    let signed = 256 + fields.map(|&b| b as i8 as isize).sum::<isize>();
    (unsigned, signed)
}

#[derive(Clone, Default)]
struct Overrides {
    path: Option<String>,
    link: Option<String>,
    size: Option<usize>,
}

// tarfile.py: def _proc_pax(self, tarfile)
pub(crate) fn pax_record<'a>(bytes: &mut &'a [u8]) -> Option<&'a [u8]> {
    let space = bytes.iter().position(|&b| b == b' ')?;
    let length = std::str::from_utf8(&bytes[..space])
        .ok()?
        .parse::<usize>()
        .ok()?;
    let record = bytes.get(space + 1..length)?.strip_suffix(b"\n")?;
    *bytes = &bytes[length..];
    Some(record)
}

impl Overrides {
    // check-wrapper-archive.py: def names_of(archive)
    fn apply(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        let invalid = || io::Error::other("invalid PAX record");
        while !bytes.is_empty() {
            let record = pax_record(&mut bytes).ok_or_else(invalid)?;
            let record = String::from_utf8_lossy(record);
            let (key, value) = record.split_once('=').ok_or_else(invalid)?;
            match key {
                "path" => self.path = Some(value.trim_end_matches('/').to_owned()),
                "linkpath" => self.link = Some(value.to_owned()),
                "size" => self.size = Some(value.parse().map_err(|_| invalid())?),
                key if key.starts_with("GNU.sparse.") => {
                    return Err(io::Error::other("unsupported sparse tar"))
                }
                _ => {}
            }
        }
        Ok(())
    }
}

// check-wrapper-archive.py: def names_of(archive)
fn members(mut bytes: &[u8]) -> io::Result<Vec<Member<'_>>> {
    if bytes.starts_with(b"\x1f\x8b")
        || (bytes.starts_with(b"BZh") && bytes.get(4..10) == Some(b"1AY&SY"))
        || bytes.starts_with(b"\xfd7zXZ\0")
    {
        return Err(io::Error::other("compressed tar archives are unsupported"));
    }
    let mut entries = Vec::new();
    let mut global = Overrides::default();
    let mut next = Overrides::default();
    let mut pending = false;
    while !bytes.is_empty() {
        let (header, rest) = bytes
            .split_first_chunk::<512>()
            .ok_or_else(|| io::Error::other("truncated tar header"))?;
        if header.iter().all(|&b| b == 0) && !pending {
            return Ok(entries);
        }
        let sum = number(&header[148..156])?;
        let (unsigned, signed) = checksums(header);
        if sum != unsigned && sum != signed as usize {
            return Err(io::Error::other("bad tar checksum"));
        }
        let mut kind = header[156];
        if kind == b'S' {
            return Err(io::Error::other("unsupported sparse tar"));
        }
        let extended = matches!(kind, b'x' | b'g' | b'X' | b'L' | b'K');
        let size = number(&header[124..136])?;
        let size = match kind {
            b'1'..=b'6' => 0,
            _ if extended => size,
            _ => next.size.unwrap_or(size),
        };
        let padded = size
            .checked_next_multiple_of(512)
            .ok_or_else(|| io::Error::other("tar member too large"))?;
        let (block, remaining) = rest
            .split_at_checked(padded)
            .ok_or_else(|| io::Error::other("ReadError: unexpected end of data"))?;
        let data = &block[..size];
        bytes = remaining;
        if extended {
            match kind {
                b'g' => {
                    global.apply(data)?;
                    next = global.clone();
                }
                b'L' => next.path = Some(field(data)),
                b'K' => next.link = Some(field(data)),
                _ => next.apply(data)?,
            }
            pending = true;
            continue;
        }
        let mut name = next.path.unwrap_or_else(|| {
            let name = field(&header[..100]);
            let prefix = field(&header[345..500]);
            if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            }
        });
        if kind == 0 && name.ends_with('/') {
            kind = b'5';
        }
        if kind == b'5' {
            name.truncate(name.trim_end_matches('/').len());
        }
        let link = next.link.unwrap_or_else(|| field(&header[157..257]));
        entries.push(Member {
            name,
            kind,
            link,
            data,
        });
        next = global.clone();
        pending = false;
    }
    if entries.is_empty() || pending {
        return Err(io::Error::other("empty or truncated tar archive"));
    }
    Ok(entries)
}

// check-wrapper-archive.py: def names_of(archive)
fn clean(name: &str) -> &str {
    name.trim_start_matches(['.', '/'])
}

// check-wrapper-archive.py: def names_of(archive)
pub fn names_of(archive: &Path) -> io::Result<HashSet<String>> {
    Ok(members(&fs::read(archive)?)?
        .iter()
        .map(|member| clean(&member.name))
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect())
}

// check-wrapper-archive.py: def text_of(archive, suffix)
pub fn text_of(archive: &Path, suffix: &str) -> io::Result<String> {
    let bytes = fs::read(archive)?;
    let entries = members(&bytes)?;
    let mut index = entries
        .iter()
        .position(|m| clean(&m.name) == suffix)
        .ok_or_else(|| io::Error::other(format!("missing {suffix}")))?;
    let mut visited = HashSet::new();
    while visited.insert(index) {
        let member = &entries[index];
        match member.kind {
            b'1' | b'2' => {
                let (scope, target) = if member.kind == b'1' {
                    (&entries[..index], member.link.clone())
                } else {
                    let parent = member.name.rsplit_once('/').map_or("", |(p, _)| p);
                    let target = if parent.is_empty() {
                        member.link.clone()
                    } else {
                        format!("{parent}/{}", member.link)
                    };
                    (&entries[..], target)
                };
                let name = posix_path::normpath(&target);
                index = scope
                    .iter()
                    .rposition(|m| posix_path::normpath(&m.name) == name)
                    .ok_or_else(|| {
                        let error = format!("linkname {} not found", python_str::repr(&target));
                        io::Error::other(format!("KeyError: {}", python_str::repr(&error)))
                    })?;
            }
            b'3'..=b'6' => return Err(io::Error::other(format!("missing text {suffix}"))),
            _ => {
                return python_str::utf8_decode(member.data)
                    .map_err(|error| io::Error::other(format!("UnicodeDecodeError: {error}")))
            }
        }
    }
    Err(io::Error::other("cyclic tar link"))
}

// check-wrapper-archive.py: def check(archive)
pub fn check(archive: &Path) -> io::Result<Vec<String>> {
    if !archive.is_file() {
        return Ok(vec![format!("missing archive {}", archive.display())]);
    }
    let mut problems = Vec::new();
    let found = names_of(archive)?;
    for path in REQUIRED {
        if !found.contains(path) {
            problems.push(format!("missing {path}"));
        }
    }
    for path in FORBIDDEN {
        if found.contains(path) {
            problems.push(format!("forbidden binary {path}"));
        }
    }
    if problems.is_empty() {
        let script = text_of(archive, SCRIPT)?;
        if !script.contains("RELEASE_XCODE_BUILD=27A266a") {
            problems.push("distribution pin 27A266a is absent".into());
        }
        if script.contains("27A266a") && script.contains("SKIP") {
            problems.push("distribution script names a skip for the pin".into());
        }
    }
    Ok(problems)
}

// check-wrapper-archive.py: def main()
fn report(archive: &Path) -> io::Result<(u8, String)> {
    let problems = check(archive)?;
    let digest = if archive.is_file() {
        sha256::hexdigest(&fs::read(archive)?)
    } else {
        "absent".into()
    };
    if problems.is_empty() {
        return Ok((
            0,
            format!(
                "wrapper archive {digest} OK required={} forbidden=0\n",
                REQUIRED.len()
            ),
        ));
    }
    let mut out = format!("wrapper archive {digest} FAILED\n");
    for problem in problems {
        out.push_str(&format!("- {problem}\n"));
    }
    Ok((1, out))
}

// check-wrapper-archive.py: def main()
pub fn main(argv: &[String]) -> (u8, String, String) {
    let [path] = argv else {
        return (
            1,
            String::new(),
            "usage: check-wrapper-archive.py ARCHIVE\n".into(),
        );
    };
    match report(Path::new(&posix_path::pure(path))) {
        Ok((code, out)) => (code, out, String::new()),
        Err(error) => (1, String::new(), format!("{error}\n")),
    }
}
