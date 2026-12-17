use crate::posix_path::{abspath, expanduser, pure};
use crate::python_str::{decimal_value, fsdecode, is_word, isspace};
use std::borrow::Cow;
use std::path::Path;

pub const HIDDEN_PATH: &str = "(a folder outside your home; not shown)";

// agiw/redact.py: def _home_variants(home)
pub fn home_variants(home: &str) -> Vec<String> {
    let mut variants = vec![
        home.to_owned(),
        home.trim_end_matches(['/', '\\']).to_owned(),
    ];
    if let Ok(resolved) = crate::machine_state::resolve(Path::new(home)) {
        variants.push(resolved.into_os_string().into_string().expect("UTF-8 path"));
    }
    if home.contains('\\') {
        variants.push(home.replace('\\', "/"));
    }
    variants.retain(|v| v.trim_matches(['/', '\\']).chars().count() >= 2);
    variants.sort();
    variants.dedup();
    variants.sort_by_key(|v| std::cmp::Reverse(v.chars().count()));
    variants
}

// agiw/redact.py: def redact(text, home=None)
fn replace(text: &str, replacement: &str, matched: impl Fn(Option<char>, &str) -> usize) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut previous = None;
    while let Some(ch) = rest.chars().next() {
        let n = matched(previous, rest);
        if n > 0 {
            out.push_str(replacement);
            previous = rest[..n].chars().next_back();
            rest = &rest[n..];
        } else {
            out.push(ch);
            previous = Some(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    out
}

// agiw/redact.py: def redact(text, home=None)
fn folded(ch: char) -> char {
    let lower = ch.to_lowercase().next().expect("lowercase");
    let mut upper = lower.to_uppercase();
    let first = upper.next().expect("uppercase");
    if upper.next().is_none() {
        first
    } else {
        lower
    }
}

// agiw/redact.py: def redact(text, home=None)
fn prefix(text: &str, pattern: &str, ignore_case: bool) -> Option<usize> {
    if !ignore_case {
        return text.starts_with(pattern).then_some(pattern.len());
    }
    let mut cursor = text.chars();
    for expected in pattern.chars() {
        if folded(cursor.next()?) != folded(expected) {
            return None;
        }
    }
    Some(text.len() - cursor.as_str().len())
}

// agiw/redact.py: def redact(text, home=None)
fn share_end(text: &str, start: usize, allow_empty: bool) -> usize {
    let length = text[start..]
        .find(|ch| isspace(ch) || matches!(ch, '\'' | '"'))
        .unwrap_or(text.len() - start);
    if allow_empty || length > 0 {
        start + length
    } else {
        0
    }
}

// agiw/redact.py: def redact(text, home=None)
fn mounted(_: Option<char>, text: &str) -> usize {
    for root in ["/Volumes/", "/mnt/", "/media/"] {
        if text.starts_with(root) {
            return share_end(text, root.len(), false);
        }
    }
    if let Some(user) = text.strip_prefix("/run/user/") {
        let tail = user.trim_start_matches(|ch| decimal_value(ch).is_some());
        if tail.len() < user.len() && tail.starts_with("/gvfs/") {
            return share_end(text, text.len() - tail.len() + "/gvfs/".len(), false);
        }
    }
    0
}

// CPython 3.13, Lib/pathlib/_local.py: def expanduser(self)
fn home_or_default(home: Option<&str>) -> Cow<'_, str> {
    if let Some(home) = home {
        return Cow::Borrowed(home);
    }
    let home = std::env::var_os("HOME")
        .or_else(|| agiw_posix_sys::passwd_home(None))
        .map(|path| fsdecode(&path));
    let expanded = expanduser("~", home.as_ref().and_then(crate::json::PyStr::as_str));
    if expanded.starts_with('~') {
        panic!("RuntimeError: Could not determine home directory.");
    }
    Cow::Owned(pure(&expanded))
}

// agiw/redact.py: def redact(text, home=None)
pub fn redact(text: &str, home: Option<&str>) -> String {
    let mut out = text.to_owned();
    for variant in home_variants(&home_or_default(home)) {
        let ignore = variant.contains('\\')
            || (variant.as_bytes()[0].is_ascii_alphabetic()
                && variant.as_bytes().get(1) == Some(&b':'));
        out = replace(&out, "~", |_, rest| {
            prefix(rest, &variant, ignore)
                .filter(|&size| {
                    rest[size..].chars().next().is_none_or(|ch| {
                        isspace(ch) || matches!(ch, '\\' | '/' | '\'' | '"' | ')' | ',' | ':' | ';')
                    })
                })
                .unwrap_or(0)
        });
    }
    out = replace(&out, "[sealed secret]", |_, rest| {
        let Some(data) = rest.strip_prefix("dpapi1:") else {
            return 0;
        };
        let n = data
            .bytes()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'='))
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
        let n = rest.bytes().take_while(u8::is_ascii_hexdigit).count();
        if n >= 32 {
            n
        } else {
            0
        }
    });
    out = replace(&out, "[share path]", |_, rest| {
        let Some(server) = rest.strip_prefix(r"\\") else {
            return 0;
        };
        let Some(n) = server.find(|ch| ch == '\\' || isspace(ch)) else {
            return 0;
        };
        if n > 0 && server[n..].starts_with('\\') {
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
            if let Some(n) = prefix(rest, scheme, true) {
                return share_end(rest, n, false);
            }
        }
        0
    });
    replace(&out, "[share path]", mounted)
}

// agiw/redact.py: def show_path(path, home=None)
pub fn show_path(path: &Path, home: Option<&str>) -> String {
    let home = abspath(&home_or_default(home));
    let path = abspath(path.to_str().expect("UTF-8 path"));
    if home.starts_with("//") == path.starts_with("//") {
        if let Ok(relative) = Path::new(&path).strip_prefix(home) {
            if relative.as_os_str().is_empty() {
                return "~".to_owned();
            }
            return format!("~/{}", relative.display());
        }
    }
    HIDDEN_PATH.to_owned()
}
