#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplitResult {
    pub scheme: String,
    pub netloc: String,
    pub path: String,
    pub query: String,
    pub fragment: String,
}

pub const VALUE_ERROR: &str = "VALUEERROR";

pub const NFKC_NETLOC_SEPARATORS: [char; 19] = [
    '\u{2047}', '\u{2048}', '\u{2049}', '\u{2100}', '\u{2101}', '\u{2105}', '\u{2106}', '\u{2a74}',
    '\u{fe13}', '\u{fe16}', '\u{fe55}', '\u{fe56}', '\u{fe5f}', '\u{fe6b}', '\u{ff03}', '\u{ff0f}',
    '\u{ff1a}', '\u{ff1f}', '\u{ff20}',
];

// CPython 3.13, Lib/urllib/parse.py: def _splitnetloc(url, start=0)
fn splitnetloc(url: &str) -> (String, String) {
    let rest = &url[2..];
    let delim = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    (rest[..delim].to_string(), rest[delim..].to_string())
}

// CPython 3.13, Lib/urllib/parse.py: def _check_bracketed_host(hostname)
fn check_bracketed_host(hostname: &str) -> Result<(), &'static str> {
    if let Some(rest) = hostname.strip_prefix(['v', 'V']) {
        let Some((hex, tail)) = rest.split_once('.') else {
            return Err(VALUE_ERROR);
        };
        let valid = !hex.is_empty()
            && hex.chars().all(|c| c.is_ascii_hexdigit())
            && !tail.is_empty()
            && !tail.contains('\n');
        return if valid { Ok(()) } else { Err(VALUE_ERROR) };
    }
    match crate::ip_address::ip_address(hostname) {
        Some(crate::ip_address::IpAddress::V6(_)) => Ok(()),
        _ => Err(VALUE_ERROR),
    }
}

// CPython 3.13, Lib/urllib/parse.py: def _check_bracketed_netloc(netloc)
fn check_bracketed_netloc(netloc: &str) -> Result<(), &'static str> {
    let host_and_port = netloc.rsplit_once('@').map_or(netloc, |(_, host)| host);
    let hostname = match host_and_port.split_once('[') {
        Some((before, bracketed)) => {
            if !before.is_empty() {
                return Err(VALUE_ERROR);
            }
            let (hostname, port) = bracketed.split_once(']').unwrap_or((bracketed, ""));
            if !port.is_empty() && !port.starts_with(':') {
                return Err(VALUE_ERROR);
            }
            hostname
        }
        None => host_and_port
            .split_once(':')
            .map_or(host_and_port, |(hostname, _)| hostname),
    };
    check_bracketed_host(hostname)
}

// CPython 3.13, Lib/urllib/parse.py: def _checknetloc(netloc)
fn checknetloc(netloc: &str) -> Result<(), &'static str> {
    if netloc.chars().any(|c| NFKC_NETLOC_SEPARATORS.contains(&c)) {
        return Err(VALUE_ERROR);
    }
    Ok(())
}

// CPython 3.13, Lib/urllib/parse.py: def urlsplit(url, scheme='', allow_fragments=True)
pub(crate) fn urlsplit_text(raw: &crate::json::PyStr) -> Result<SplitResult, &'static str> {
    match raw.as_str() {
        Some(url) => urlsplit(url),
        None => urlsplit(&crate::python_str::fs_text(
            raw,
            Some(char::REPLACEMENT_CHARACTER),
        )),
    }
}

// CPython 3.13, Lib/urllib/parse.py: def urlsplit(url, scheme='', allow_fragments=True)
pub fn urlsplit(raw: &str) -> Result<SplitResult, &'static str> {
    let mut url: String = raw
        .trim_start_matches(|c: char| c <= ' ')
        .chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
        .collect();
    let mut scheme = String::new();
    if let Some(colon) = url.find(':') {
        let head = &url[..colon];
        let first_alpha = head.chars().next().is_some_and(|c| c.is_ascii_alphabetic());
        if colon > 0
            && first_alpha
            && head
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        {
            scheme = head.to_ascii_lowercase();
            url = url[colon + 1..].to_string();
        }
    }
    let mut netloc = String::new();
    if url.starts_with("//") {
        let (found, rest) = splitnetloc(&url);
        netloc = found;
        url = rest;
        if netloc.contains('[') != netloc.contains(']') {
            return Err(VALUE_ERROR);
        }
        if netloc.contains('[') {
            check_bracketed_netloc(&netloc)?;
        }
    }
    let mut fragment = String::new();
    if let Some((before, after)) = url.split_once('#') {
        fragment = after.to_string();
        url = before.to_string();
    }
    let mut query = String::new();
    if let Some((before, after)) = url.split_once('?') {
        query = after.to_string();
        url = before.to_string();
    }
    checknetloc(&netloc)?;
    Ok(SplitResult {
        scheme,
        netloc,
        path: url,
        query,
        fragment,
    })
}

impl SplitResult {
    // CPython 3.13, Lib/urllib/parse.py: _NetlocResultMixinStr._userinfo
    fn userinfo(&self) -> (Option<&str>, Option<&str>) {
        match self.netloc.rsplit_once('@') {
            Some((info, _)) => match info.split_once(':') {
                Some((user, password)) => (Some(user), Some(password)),
                None => (Some(info), None),
            },
            None => (None, None),
        }
    }

    // CPython 3.13, Lib/urllib/parse.py: _NetlocResultMixinStr._hostinfo
    fn hostinfo(&self) -> (&str, Option<&str>) {
        let hostinfo = self
            .netloc
            .rsplit_once('@')
            .map_or(self.netloc.as_str(), |(_, host)| host);
        let (hostname, port) = match hostinfo.split_once('[') {
            Some((_, bracketed)) => {
                let (hostname, rest) = bracketed.split_once(']').unwrap_or((bracketed, ""));
                (hostname, rest.split_once(':').map_or("", |(_, port)| port))
            }
            None => hostinfo.split_once(':').unwrap_or((hostinfo, "")),
        };
        (hostname, (!port.is_empty()).then_some(port))
    }

    // CPython 3.13, Lib/urllib/parse.py: _NetlocResultMixinBase.username
    pub fn username(&self) -> Option<&str> {
        self.userinfo().0
    }

    // CPython 3.13, Lib/urllib/parse.py: _NetlocResultMixinBase.password
    pub fn password(&self) -> Option<&str> {
        self.userinfo().1
    }

    // CPython 3.13, Lib/urllib/parse.py: _NetlocResultMixinBase.hostname
    pub fn hostname(&self) -> Option<String> {
        let hostname = self.hostinfo().0;
        if hostname.is_empty() {
            return None;
        }
        Some(match hostname.split_once('%') {
            Some((host, zone)) => format!("{}%{zone}", host.to_lowercase()),
            None => hostname.to_lowercase(),
        })
    }

    // CPython 3.13, Lib/urllib/parse.py: _NetlocResultMixinBase.port
    pub fn port(&self) -> Result<Option<u16>, &'static str> {
        let Some(port) = self.hostinfo().1 else {
            return Ok(None);
        };
        if port.len() > crate::json::INT_MAX_STR_DIGITS || !port.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(VALUE_ERROR);
        }
        let digits = port.trim_start_matches('0');
        if digits.len() > 5 {
            return Err(VALUE_ERROR);
        }
        let value: u32 = if digits.is_empty() {
            0
        } else {
            digits.parse().map_err(|_| VALUE_ERROR)?
        };
        u16::try_from(value).map(Some).map_err(|_| VALUE_ERROR)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_like_python() {
        let parts = urlsplit("HTTP://u:p@Host.Example:080//x?q#f").expect("valid");
        assert_eq!(parts.scheme, "http");
        assert_eq!(parts.netloc, "u:p@Host.Example:080");
        assert_eq!(parts.path, "//x");
        assert_eq!((parts.query.as_str(), parts.fragment.as_str()), ("q", "f"));
        assert_eq!((parts.username(), parts.password()), (Some("u"), Some("p")));
        assert_eq!(parts.hostname().as_deref(), Some("host.example"));
        assert_eq!(parts.port(), Ok(Some(80)));
        let ipv6 = urlsplit("http://[::1]:80").expect("valid");
        assert_eq!(ipv6.hostname().as_deref(), Some("::1"));
        assert_eq!(urlsplit("http://[127.0.0.1]:80"), Err(VALUE_ERROR));
        assert_eq!(urlsplit("http://[::1:80"), Err(VALUE_ERROR));
        assert_eq!(
            urlsplit("http://h:99999").expect("valid").port(),
            Err(VALUE_ERROR)
        );
        assert_eq!(
            urlsplit("http://h:+1").expect("valid").port(),
            Err(VALUE_ERROR)
        );
        assert_eq!(urlsplit("http://h:").expect("valid").port(), Ok(None));
        assert_eq!(urlsplit(" \thttp://h:1\n").expect("valid").netloc, "h:1");
    }
}
