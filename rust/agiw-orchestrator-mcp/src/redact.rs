use crate::json::PyStr;
use crate::posix_path::{absolute_path, pure_text, try_expanduser_text, PathResult};
use crate::python_str::{decimal_value, fsdecode, fsencode, is_word, isspace};
use std::path::Path;

pub const HIDDEN_PATH: &str = "(a folder outside your home; not shown)";

// agiw/redact.py: def _home_variants(home)
pub fn home_variants(home: &str) -> Vec<PyStr> {
    variants(&home.into())
}

// agiw/redact.py: def _home_variants(home)
fn variants(home: &PyStr) -> Vec<PyStr> {
    let slash = |c: &u32| matches!(c, 47 | 92);
    let end = home.len() - home.codepoints().rev().take_while(slash).count();
    let mut variants = vec![home.clone(), home.slice(0, end)];
    if let Some(resolved) = fsencode(home)
        .ok()
        .and_then(|s| crate::machine_state::resolve(Path::new(&s)).ok())
    {
        variants.push(fsdecode(resolved.as_os_str()));
    }
    if home.contains("\\") {
        variants.push(
            home.codepoints()
                .map(|c| if c == 92 { 47 } else { c })
                .collect(),
        );
    }
    variants.retain(|v| {
        let mut points = v.codepoints();
        points.position(|c| !slash(&c)).is_some() && points.any(|c| !slash(&c))
    });
    variants.sort();
    variants.dedup();
    variants.sort_by_key(|v| std::cmp::Reverse(v.len()));
    variants
}

// agiw/redact.py: def redact(text, home=None)
fn replace(
    text: &PyStr,
    replacement: &str,
    matched: impl Fn(Option<char>, &[u32]) -> usize,
) -> PyStr {
    let points: Vec<_> = text.codepoints().collect();
    let mut out = PyStr::new();
    let mut index = 0;
    while index < points.len() {
        let previous = index.checked_sub(1).and_then(|i| char::from_u32(points[i]));
        let n = matched(previous, &points[index..]);
        if n > 0 {
            out.push_str(replacement);
            index += n;
        } else {
            out.push_codepoint(points[index]);
            index += 1;
        }
    }
    out
}

// agiw/redact.py: def redact(text, home=None)
fn folded(code: u32) -> u32 {
    let Some(ch) = char::from_u32(code) else {
        return code;
    };
    let lower = u32::from(ch.to_lowercase().next().expect("lowercase"));
    match lower {
        0x0069 | 0x0131 => 0x0069,
        0x0073 | 0x017f => 0x0073,
        0x00b5 | 0x03bc => 0x00b5,
        0x0345 | 0x03b9 | 0x1fbe => 0x0345,
        0x0390 | 0x1fd3 => 0x0390,
        0x03b0 | 0x1fe3 => 0x03b0,
        0x03b2 | 0x03d0 => 0x03b2,
        0x03b5 | 0x03f5 => 0x03b5,
        0x03b8 | 0x03d1 => 0x03b8,
        0x03ba | 0x03f0 => 0x03ba,
        0x03c0 | 0x03d6 => 0x03c0,
        0x03c1 | 0x03f1 => 0x03c1,
        0x03c2 | 0x03c3 => 0x03c2,
        0x03c6 | 0x03d5 => 0x03c6,
        0x0432 | 0x1c80 => 0x0432,
        0x0434 | 0x1c81 => 0x0434,
        0x043e | 0x1c82 => 0x043e,
        0x0441 | 0x1c83 => 0x0441,
        0x0442 | 0x1c84 | 0x1c85 => 0x0442,
        0x044a | 0x1c86 => 0x044a,
        0x0463 | 0x1c87 => 0x0463,
        0x1c88 | 0xa64b => 0x1c88,
        0x1e61 | 0x1e9b => 0x1e61,
        0xfb05 | 0xfb06 => 0xfb05,
        other => {
            let Some(lower_ch) = char::from_u32(other) else {
                return other;
            };
            let mut upper = lower_ch.to_uppercase();
            let first = upper.next().expect("uppercase");
            u32::from(if upper.next().is_none() {
                first
            } else {
                lower_ch
            })
        }
    }
}

// agiw/redact.py: def redact(text, home=None)
fn prefix(text: &[u32], pattern: &str) -> bool {
    text.len() >= pattern.len() && pattern.bytes().zip(text).all(|(x, &y)| u32::from(x) == y)
}

// agiw/redact.py: def redact(text, home=None)
fn share_end(text: &[u32], start: usize, allow_empty: bool) -> usize {
    let length = text[start..]
        .iter()
        .take_while(|&&c| !matches!(c, 39 | 34) && !char::from_u32(c).is_some_and(isspace))
        .count();
    if allow_empty || length > 0 {
        start + length
    } else {
        0
    }
}

// agiw/redact.py: def redact(text, home=None)
fn mounted(_: Option<char>, text: &[u32]) -> usize {
    for root in ["/Volumes/", "/mnt/", "/media/"] {
        if prefix(text, root) {
            return share_end(text, root.len(), false);
        }
    }
    if prefix(text, "/run/user/") {
        let user = &text["/run/user/".len()..];
        let n = user
            .iter()
            .take_while(|&&c| char::from_u32(c).and_then(decimal_value).is_some())
            .count();
        if n > 0 && prefix(&user[n..], "/gvfs/") {
            return share_end(text, "/run/user/".len() + n + "/gvfs/".len(), false);
        }
    }
    0
}

// CPython 3.13, Lib/pathlib/_local.py: def expanduser(self)
fn home_or_default(home: Option<&str>) -> PathResult<PyStr> {
    if let Some(home) = home {
        return Ok(PyStr::from(home));
    }
    let home = std::env::var_os("HOME").map(|path| fsdecode(&path));
    let expanded = try_expanduser_text(&"~".into(), home.as_ref())
        .map_err(|message| ("VALUEERROR", message.to_owned()))?;
    if expanded.starts_with("~") {
        return Err(("RUNTIMEERROR", "Could not determine home directory.".into()));
    }
    Ok(pure_text(&expanded))
}

// agiw/redact.py: def redact(text, home=None)
pub fn redact(text: &str, home: Option<&str>) -> PathResult<String> {
    Ok(crate::python_str::fs_text(
        &redact_text(&text.into(), home)?,
        None,
    ))
}

// agiw/redact.py: def redact(text, home=None)
pub fn redact_text(text: &PyStr, home: Option<&str>) -> PathResult<PyStr> {
    let mut out = text.clone();
    for variant in variants(&home_or_default(home)?) {
        let pattern: Vec<_> = variant.codepoints().collect();
        let ignore = variant.contains("\\")
            || (char::from_u32(pattern[0]).is_some_and(|ch| ch.is_ascii_alphabetic())
                && pattern.get(1) == Some(&58));
        out = replace(&out, "~", |_, rest| {
            let n = pattern.len();
            let matches = rest.len() >= n
                && pattern
                    .iter()
                    .zip(rest)
                    .all(|(&x, &y)| x == y || ignore && folded(x) == folded(y));
            if matches
                && rest.get(n).is_none_or(|&c| {
                    char::from_u32(c).is_some_and(|ch| {
                        isspace(ch) || matches!(ch, '\\' | '/' | '\'' | '"' | ')' | ',' | ':' | ';')
                    })
                })
            {
                n
            } else {
                0
            }
        });
    }
    out = replace(&out, "[sealed secret]", |_, rest| {
        if !prefix(rest, "dpapi1:") {
            return 0;
        }
        let n = rest["dpapi1:".len()..]
            .iter()
            .take_while(|&&c| {
                char::from_u32(c)
                    .is_some_and(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '/' | '='))
            })
            .count();
        if n == 0 {
            0
        } else {
            n + "dpapi1:".len()
        }
    });
    out = replace(&out, "[redacted]", |prev, rest| {
        if prev.is_some_and(|ch| ch.is_ascii_hexdigit()) {
            return 0;
        }
        let n = rest
            .iter()
            .take_while(|&&c| char::from_u32(c).is_some_and(|ch| ch.is_ascii_hexdigit()))
            .count();
        if n >= 32 {
            n
        } else {
            0
        }
    });
    out = replace(&out, "[share path]", |_, rest| {
        if !prefix(rest, r"\\") {
            return 0;
        }
        let server = &rest[2..];
        let Some(n) = server
            .iter()
            .position(|&c| c == 92 || char::from_u32(c).is_some_and(isspace))
        else {
            return 0;
        };
        if n > 0 && server[n] == 92 {
            share_end(rest, 3 + n, true)
        } else {
            0
        }
    });
    out = replace(&out, "[share path]", |prev, rest| {
        if prev.is_some_and(is_word) {
            return 0;
        }
        for scheme in ["smb://", "cifs://", "afp://", "nfs://"] {
            if rest.len() >= scheme.len()
                && scheme
                    .bytes()
                    .zip(rest)
                    .all(|(x, &y)| folded(x.into()) == folded(y))
            {
                return share_end(rest, scheme.len(), false);
            }
        }
        0
    });
    Ok(replace(&out, "[share path]", mounted))
}

// agiw/redact.py: def show_path(path, home=None)
pub fn show_path(path: &Path, home: Option<&str>) -> PathResult<PyStr> {
    let home = crate::python_str::fsencode_with_message(&home_or_default(home)?)?;
    show_path_in(path, Path::new(&home))
}

// agiw/redact.py: def show_path(path, home=None)
pub fn show_path_in(path: &Path, home: &Path) -> PathResult<PyStr> {
    let double = |path: &Path| {
        let bytes = path.as_os_str().as_encoded_bytes();
        bytes.starts_with(b"//") && !bytes.starts_with(b"///")
    };
    let same_root = double(home) == double(path);
    let path = absolute_path(path)?;
    let home = absolute_path(home)?;
    if same_root {
        if let Ok(relative) = path.strip_prefix(home) {
            if relative.as_os_str().is_empty() {
                return Ok("~".into());
            }
            return Ok(PyStr::from("~/") + &fsdecode(relative.as_os_str()));
        }
    }
    Ok(HIDDEN_PATH.into())
}
