mod compression;
mod input;
mod links;
mod pax;
mod policy;
mod tar;

use self::compression::Compression;
use self::links::Links;
use self::tar::{members, Member, TextMode};
use crate::json::PyStr;
use crate::{posix_path, python_str, sha256};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::rc::Rc;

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

// check-wrapper-archive.py: def names_of(archive)
fn field(bytes: &[u8]) -> &[u8] {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    &bytes[..end]
}

// tarfile.py: def calc_chksums(buf)
fn checksums(header: &[u8; 512]) -> (usize, isize) {
    let fields = header[..148].iter().chain(&header[156..]);
    let unsigned = 256 + fields.clone().map(|&b| b as usize).sum::<usize>();
    let signed = 256 + fields.map(|&b| b as i8 as isize).sum::<isize>();
    (unsigned, signed)
}

// tarfile.py: def _proc_pax(self, tarfile)
fn pax_record<'a>(bytes: &mut &'a [u8]) -> Option<&'a [u8]> {
    let space = bytes.iter().position(|&b| b == b' ')?;
    let length = std::str::from_utf8(&bytes[..space])
        .ok()?
        .parse::<usize>()
        .ok()?;
    let record = bytes.get(space + 1..length)?.strip_suffix(b"\n")?;
    *bytes = &bytes[length..];
    Some(record)
}

// tarfile.py: def nts(s, encoding, errors)
fn decode(bytes: &[u8]) -> PyStr {
    python_str::fsdecode(OsStr::from_bytes(bytes))
}

// CPython bytes.__repr__, used by gzip and the in-band sparse reader.
fn bytes_repr(bytes: &[u8]) -> String {
    let quote = if bytes.contains(&b'\'') && !bytes.contains(&b'"') {
        '"'
    } else {
        '\''
    };
    let mut result = format!("b{quote}");
    for &byte in bytes {
        match byte {
            b'\t' => result.push_str("\\t"),
            b'\n' => result.push_str("\\n"),
            b'\r' => result.push_str("\\r"),
            b' '..=b'~' => {
                if byte == b'\\' || byte == quote as u8 {
                    result.push('\\');
                }
                result.push(byte.into());
            }
            _ => result.push_str(&format!("\\x{byte:02x}")),
        }
    }
    result.push(quote);
    result
}

// tarfile.py: def _apply_pax_info(self, pax_headers, encoding, errors)
fn trim_slashes(name: Rc<PyStr>) -> Rc<PyStr> {
    if !name.ends_with("/") {
        return name;
    }
    let n = name.codepoints().rev().take_while(|&c| c == 47).count();
    Rc::new(name.slice(0, name.len() - n))
}

// check-wrapper-archive.py: def relative_member(name)
pub fn relative_member(name: &PyStr) -> Option<PyStr> {
    if name.starts_with("/") || name.starts_with("\\") || name.codepoints().nth(1) == Some(58) {
        return None;
    }
    let mut relative = PyStr::new();
    for part in name.split('/').filter(|part| !part.is_empty()) {
        if part == "." || part == ".." {
            return None;
        }
        if !relative.is_empty() {
            relative.push('/');
        }
        relative.append(&part);
    }
    (!relative.is_empty()).then_some(relative)
}

// check-wrapper-archive.py: def names_of(archive)
fn names(entries: &[Member]) -> io::Result<(HashSet<PyStr>, Vec<&PyStr>)> {
    // Count expanded characters before copying shared PAX paths.
    let mut remaining: usize = 1 << 20;
    let mut found = HashSet::new();
    let mut unsafe_names = Vec::new();
    for member in entries {
        if let Some(name) = relative_member(&member.name) {
            found.insert(name);
        } else if !member.name.is_empty() {
            remaining = remaining
                .checked_sub("unsafe member name ".len() + member.name.len())
                .ok_or_else(|| io::Error::other("ReadError: too many unsafe member names"))?;
            unsafe_names.push(member.name.as_ref());
        }
    }
    Ok((found, unsafe_names))
}

// Regular files only. Directories and links keep their names for forbidden checks.
fn regular_files(entries: &[Member]) -> HashSet<PyStr> {
    let mut files = HashSet::new();
    for member in entries {
        // Match tarfile.TarInfo.isfile(): regular, contiguous, and GNU sparse.
        if matches!(member.kind, 0 | b'0' | b'7' | b'S') {
            if let Some(name) = relative_member(&member.name) {
                files.insert(name);
            }
        }
    }
    files
}

// check-wrapper-archive.py: def names_of(archive)
pub fn names_of(archive: &Path) -> io::Result<(HashSet<PyStr>, Vec<PyStr>)> {
    let (entries, _, _) = members(&fs::read(archive)?)?;
    let (found, unsafe_names) = names(&entries)?;
    Ok((found, unsafe_names.into_iter().cloned().collect()))
}

// tarfile.py: def _getmember(self, name, tarinfo=None, normalize=False)
fn link_key(name: &PyStr) -> String {
    // Keep literal backslashes distinct from escaped surrogate code points.
    let escaped = name.map_utf8(|s| s.replace('\\', "\\\\"));
    posix_path::normpath(&python_str::fs_text(&escaped, None))
}

// tarfile.py: _find_link_target joins only nonempty dirname/linkname parts.
// Keep the unnormalized spelling for KeyError, including an empty GNU K.
fn symlink_target(member: &Member) -> Rc<PyStr> {
    let Some((mut parent, _)) = member.name.rsplit_once("/") else {
        return member.link.clone();
    };
    let parent = if parent.codepoints().all(|c| c == 47) {
        parent.push('/');
        Rc::new(parent)
    } else {
        trim_slashes(Rc::new(parent))
    };
    if member.link.is_empty() {
        parent
    } else {
        Rc::new(Rc::unwrap_or_clone(parent) + "/" + member.link.as_ref())
    }
}

// check-wrapper-archive.py: def text_of(archive, suffix)
pub fn text_of(archive: &Path, suffix: &str) -> io::Result<String> {
    let bytes = fs::read(archive)?;
    let (entries, compression, policy) = members(&bytes)?;
    if let Some(reason) = policy.compression_error {
        return Err(reason);
    }
    let links = Links::new(&entries);
    links.validate()?;
    text(
        &bytes,
        compression,
        &entries,
        &links,
        suffix,
        TextMode::Exact,
    )
}

// check-wrapper-archive.py: def text_of(archive, suffix)
fn text(
    bytes: &[u8],
    compression: Compression,
    entries: &[Member],
    links: &Links,
    suffix: &str,
    mode: TextMode,
) -> io::Result<String> {
    let index = entries
        .iter()
        .position(|m| relative_member(&m.name).is_some_and(|name| name == suffix))
        .ok_or_else(|| io::Error::other(format!("missing {suffix}")))?;
    let member = links.resolve(entries, index)?;
    if matches!(member.kind, b'3'..=b'6') {
        return Err(io::Error::other(format!("missing text {suffix}")));
    }
    std::thread::scope(|scope| {
        let mut input = input::Input::new(scope, bytes, compression)?;
        member.read(&mut input, mode)
    })
}

// check-wrapper-archive.py: def check(archive)
fn skips_pin(line: &str) -> bool {
    // Python re.IGNORECASE also matches these non-ASCII variants of s, k and i.
    let folded: String = line
        .chars()
        .map(|c| match c {
            'ſ' => 's',
            'K' => 'k',
            'İ' | 'ı' => 'i',
            _ => c.to_ascii_lowercase(),
        })
        .collect();
    folded.contains("skip") && folded.contains("27a266a")
}

// check-wrapper-archive.py: def check(archive)
pub fn check(archive: &Path) -> io::Result<Vec<PyStr>> {
    if !archive.is_file() {
        return Ok(vec![format!("missing archive {}", archive.display()).into()]);
    }
    let mut problems = Vec::new();
    let bytes = fs::read(archive)?;
    let (entries, compression, policy) = members(&bytes)?;
    let (found, unsafe_names) = names(&entries)?;
    let files = regular_files(&entries);
    for path in REQUIRED {
        if !files.contains(&PyStr::from(path)) {
            problems.push(format!("missing {path}").into());
        }
    }
    for path in FORBIDDEN {
        if found.contains(&PyStr::from(path)) {
            problems.push(format!("forbidden binary {path}").into());
        }
    }
    for name in unsafe_names {
        problems.push(PyStr::from("unsafe member name ") + name);
    }
    if problems.is_empty() {
        let links = Links::new(&entries);
        let script = text(
            &bytes,
            compression,
            &entries,
            &links,
            SCRIPT,
            TextMode::CheckPin,
        )?;
        if !script.contains("RELEASE_XCODE_BUILD=27A266a") {
            problems.push("distribution pin 27A266a is absent".into());
        }
        if script.split('\n').any(skips_pin) {
            problems.push("distribution script names a skip for the pin".into());
        }
        if problems.is_empty() {
            policy.finish()?;
            links.validate()?;
        }
    }
    Ok(problems)
}

// Keep printable names and surrogateescaped bytes intact. An archive name,
// member name or error detail must never add a line to the CLI report.
fn escape_controls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' | '\u{2029}' => out.push_str(&format!("\\u{:04x}", c as u32)),
            _ if c.is_control() => out.push_str(&format!("\\x{:02x}", c as u32)),
            _ => out.push(c),
        }
    }
    out
}

// check-wrapper-archive.py: def main()
fn report(archive: &Path) -> io::Result<(u8, PyStr)> {
    let problems = check(archive)?;
    let digest = if archive.is_file() {
        sha256::hexdigest_reader(fs::File::open(archive)?)?
    } else {
        "absent".into()
    };
    if problems.is_empty() {
        return Ok((
            0,
            format!(
                "wrapper archive {digest} OK required={} forbidden=0\n",
                REQUIRED.len()
            )
            .into(),
        ));
    }
    let mut out = PyStr::from(format!("wrapper archive {digest} FAILED"));
    for problem in problems {
        out.push_str(" - ");
        out.append(&problem.map_utf8(escape_controls));
    }
    out.push('\n');
    Ok((1, out))
}

// check-wrapper-archive.py: def main()
pub fn main(argv: &[String]) -> (u8, PyStr, String) {
    let [path] = argv else {
        return (
            1,
            PyStr::new(),
            "usage: check-wrapper-archive.py ARCHIVE\n".into(),
        );
    };
    match report(Path::new(&posix_path::pure(path))) {
        Ok((code, out)) => (code, out, String::new()),
        Err(error) => (
            1,
            PyStr::new(),
            format!("{}\n", escape_controls(&error.to_string())),
        ),
    }
}
