use crate::argparse::{ArgumentParser, Parsed};
use crate::bundle_nisi;
use crate::json::{self, Value};
use crate::json_bytes::{self, Encoding};
use crate::py_int::PyInt;
use crate::python_str::{decimal_value, int_digits, repr, utf8_decode};
use crate::sha256::hexdigest;
use crate::url_split::{self, SplitResult};
use std::collections::BTreeMap;

const DESCRIPTION: &str = "Compare the vendored Nisi pin with the latest GitHub release.

The pin is ``MANIFEST_SHA256`` in ``bundle_nisi.py`` and the version inside the
manifest bytes that hash to it. The upstream repository is the ``owner/nisi``
named by that manifest's ``source_url``. The CLI only sends GET requests for
the public release manifest. It does not update the vendored copy.
";
const ASSET_HOSTS: [&str; 3] = [
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];
const MAX_MANIFEST_BYTES: usize = 65_536;
const MAX_REDIRECTIONS: usize = 3;
const MAX_REPEATS: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub code: &'static str,
    pub message: String,
    pub relation: Option<String>,
}

impl Error {
    // nisi_release_pin.py: def __post_init__(self)
    fn value(message: impl Into<String>) -> Self {
        Self {
            code: "VALUEERROR",
            message: message.into(),
            relation: None,
        }
    }

    // nisi_release_pin.py: def __init__(self, relation, message)
    pub fn nisi_pin_error(relation: &str, message: impl Into<String>) -> Result<Self, Self> {
        if !matches!(relation, "behind" | "ahead" | "mismatch") {
            return Err(Self::value(format!(
                "Unknown Nisi pin relation: {relation}"
            )));
        }
        Ok(Self {
            code: "NISIPINERROR",
            message: message.into(),
            relation: Some(relation.into()),
        })
    }
}

impl From<bundle_nisi::Error> for Error {
    // nisi_release_pin.py: def main(argv=None)
    fn from(value: bundle_nisi::Error) -> Self {
        Self {
            code: value.code,
            message: value.message,
            relation: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NisiPin {
    pub version: String,
    pub manifest_sha256: String,
}

// nisi_release_pin.py: def __post_init__(self)
fn sha256_valid(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

// nisi_release_pin.py: def _version_key(version)
fn version_parts(version: &str) -> Result<[&str; 3], Error> {
    let invalid = || Error::value(format!("Invalid Nisi version: {}", repr(version)));
    let parts: Vec<_> = version.split('.').collect();
    let parts: [&str; 3] = parts.try_into().map_err(|_| invalid())?;
    for part in parts {
        let mut chars = part.chars();
        if part != "0"
            && !(matches!(chars.next(), Some('1'..='9'))
                && chars.all(|c| decimal_value(c).is_some()))
        {
            return Err(invalid());
        }
    }
    Ok(parts)
}

impl NisiPin {
    // nisi_release_pin.py: def __post_init__(self)
    pub fn new(version: &str, manifest_sha256: &str) -> Result<Self, Error> {
        version_parts(version)?;
        if !sha256_valid(manifest_sha256) {
            return Err(Error::value(format!(
                "Invalid manifest SHA-256: {}",
                repr(manifest_sha256)
            )));
        }
        Ok(Self {
            version: version.into(),
            manifest_sha256: manifest_sha256.into(),
        })
    }
}

// nisi_release_pin.py: def _version_key(version)
pub fn version_key(version: &str) -> Result<[PyInt; 3], Error> {
    let parts = version_parts(version)?;
    let number = |part: &str| {
        let (_, digits) = int_digits(part).ok_or_else(|| {
            Error::value(format!(
                "Exceeds the limit ({} digits) for integer string conversion: value has {} digits; \
                 use sys.set_int_max_str_digits() to increase the limit",
                json::INT_MAX_STR_DIGITS,
                part.chars().count()
            ))
        })?;
        Ok::<_, Error>(PyInt::from_digits(false, &digits))
    };
    Ok([number(parts[0])?, number(parts[1])?, number(parts[2])?])
}

// nisi_release_pin.py: def _require_upstream(upstream)
pub fn require_upstream(upstream: &str) -> Result<&str, Error> {
    if upstream.strip_suffix("/nisi").is_some_and(|owner| {
        (1..=39).contains(&owner.len())
            && !owner.starts_with('-')
            && !owner.ends_with('-')
            && owner
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    }) {
        Ok(upstream)
    } else {
        Err(Error::value(format!(
            "Unexpected Nisi upstream: {}",
            repr(upstream)
        )))
    }
}

// nisi_release_pin.py: def _object_pairs(pairs)
pub fn object_pairs(pairs: Vec<(String, Value)>) -> Result<Value, Error> {
    let mut result = Value::Object(Vec::new());
    for (key, value) in pairs {
        if result.contains_key(&key) {
            return Err(Error::value("Duplicate JSON key in Nisi manifest"));
        }
        result.set(&key, value);
    }
    Ok(result)
}

// nisi_release_pin.py: def _manifest_document(data)
fn unicode_error(data: &[u8]) -> Error {
    let encoding = json_bytes::detect_encoding(data);
    let (width, offset, big) = match encoding {
        Encoding::Utf8 | Encoding::Utf8Sig => {
            let start = if encoding == Encoding::Utf8Sig { 3 } else { 0 };
            let message = utf8_decode(&data[start..]).expect_err("invalid UTF-8");
            return Error {
                code: "UNICODEDECODEERROR",
                message,
                relation: None,
            };
        }
        Encoding::Utf16 => (2, 2, data[0] == 0xfe),
        Encoding::Utf16Be => (2, 0, true),
        Encoding::Utf16Le => (2, 0, false),
        Encoding::Utf32 => (4, 4, data[0] == 0),
        Encoding::Utf32Be => (4, 0, true),
        Encoding::Utf32Le => (4, 0, false),
    };
    let name = format!("utf-{}-{}", width * 8, if big { "be" } else { "le" });
    let bytes = &data[offset..];
    let mut at = bytes.len() / width * width;
    let mut reason = "truncated data";
    if width == 4 {
        for (index, &word) in bytes.as_chunks::<4>().0.iter().enumerate() {
            let n = if big {
                u32::from_be_bytes(word)
            } else {
                u32::from_le_bytes(word)
            };
            if n > 0x10ffff {
                at = index * 4;
                reason = "code point not in range(0x110000)";
                break;
            }
        }
    }
    let at = at + offset;
    let end = (at + width).min(data.len()) - 1;
    let part = if at == end {
        format!("byte 0x{:02x} in position {at}", data[at])
    } else {
        format!("bytes in position {at}-{end}")
    };
    Error {
        code: "UNICODEDECODEERROR",
        message: format!("'{name}' codec can't decode {part}: {reason}"),
        relation: None,
    }
}

// nisi_release_pin.py: def _manifest_document(data)
pub fn manifest_document(data: &[u8]) -> Result<Value, Error> {
    let text = json_bytes::decode(data).ok_or_else(|| unicode_error(data))?;
    match json::decode(&text, json::LOADS_UNIQUE) {
        Ok(doc @ Value::Object(_)) => Ok(doc),
        Ok(_) => Err(Error::value("Nisi manifest is not a JSON object")),
        Err("OBJECT_PAIRS_HOOK") => Err(Error::value("Duplicate JSON key in Nisi manifest")),
        Err("JSONDECODEERROR") => Err(Error::value("Nisi manifest is not JSON")),
        Err("VALUEERROR") => Err(Error::value(
            json::loads_with_message(&text).expect_err("invalid number"),
        )),
        Err(code) => panic!("Unexpected manifest error {code}"),
    }
}

// nisi_release_pin.py: def pin_from_manifest_bytes(data)
pub fn pin_from_manifest_bytes(data: &[u8]) -> Result<NisiPin, Error> {
    let doc = manifest_document(data)?;
    let Some(Value::String(version)) = doc.get("version") else {
        return Err(Error::value("Nisi manifest has no version"));
    };
    NisiPin::new(version, &hexdigest(data))
}

// nisi_release_pin.py: def upstream_from_manifest(manifest_bytes)
pub fn upstream_from_manifest(data: &[u8]) -> Result<String, Error> {
    let doc = manifest_document(data)?;
    let (Some(Value::String(source)), Some(Value::String(version))) =
        (doc.get("source_url"), doc.get("version"))
    else {
        return Err(Error::value(
            "Nisi manifest source_url or version is missing",
        ));
    };
    let upstream = source
        .strip_prefix("https://github.com/")
        .and_then(|s| s.strip_suffix(&format!("/releases/tag/v{version}")));
    match upstream {
        Some(owner_repo)
            if require_upstream(owner_repo).is_ok() && version_parts(version).is_ok() =>
        {
            Ok(owner_repo.into())
        }
        _ => Err(Error::value(
            "Nisi manifest source_url does not match its version",
        )),
    }
}

// nisi_release_pin.py: def vendored_pin(manifest_sha256, manifest_bytes)
pub fn vendored_pin(manifest_sha256: &str, data: &[u8]) -> Result<NisiPin, Error> {
    if !sha256_valid(manifest_sha256) {
        return Err(Error::value(format!(
            "Invalid MANIFEST_SHA256 pinned in bundle_nisi.py: {}",
            repr(manifest_sha256)
        )));
    }
    let actual = hexdigest(data);
    if actual != manifest_sha256 {
        return Err(Error::value(format!(
            "Vendored Nisi manifest SHA-256 {actual} does not match \
             MANIFEST_SHA256 {manifest_sha256} pinned in bundle_nisi.py"
        )));
    }
    pin_from_manifest_bytes(data)
}

// nisi_release_pin.py: def compare_nisi_pin(pinned, latest, upstream)
pub fn compare_nisi_pin(pinned: &NisiPin, latest: &NisiPin, upstream: &str) -> Result<(), Error> {
    require_upstream(upstream)?;
    if pinned == latest {
        return Ok(());
    }
    let order = version_key(&pinned.version)?.cmp(&version_key(&latest.version)?);
    let pinned_text = format!(
        "Vendored Nisi {} (manifest SHA-256 {})",
        pinned.version, pinned.manifest_sha256
    );
    let latest_text = format!(
        "the latest {upstream} release {} (manifest SHA-256 {})",
        latest.version, latest.manifest_sha256
    );
    let (relation, message) = match order {
        std::cmp::Ordering::Less => (
            "behind",
            format!(
                "{pinned_text} is behind {latest_text}. Update the vendored copy and \
                 MANIFEST_SHA256 in bundle_nisi.py."
            ),
        ),
        std::cmp::Ordering::Equal => (
            "mismatch",
            format!("{pinned_text} does not match {latest_text}."),
        ),
        std::cmp::Ordering::Greater => {
            ("ahead", format!("{pinned_text} is ahead of {latest_text}."))
        }
    };
    Err(Error::nisi_pin_error(relation, message)?)
}

#[derive(Debug, Default)]
pub struct ReleaseRedirects {
    pub urls: Vec<String>,
}

// nisi_release_pin.py: def redirect_request(self, req, fp, code, msg, headers, newurl)
fn split(url: &str) -> Result<SplitResult, Error> {
    url_split::urlsplit(url).map_err(|_| {
        let netloc = url.split_once("//").map_or("", |(_, tail)| {
            tail.split(['/', '?', '#']).next().expect("netloc")
        });
        if let Some((_, rest)) = netloc
            .rsplit('@')
            .next()
            .and_then(|part| part.strip_prefix('['))
            .and_then(|s| s.split_once(']').map(|(host, port)| (port, host)))
            .filter(|(port, _)| port.is_empty() || port.starts_with(':'))
        {
            if rest.starts_with(['v', 'V']) {
                return Error::value("IPvFuture address is invalid");
            }
            if matches!(
                crate::ip_address::ip_address(rest),
                Some(crate::ip_address::IpAddress::V4(_))
            ) {
                return Error::value("An IPv4 address cannot be in brackets");
            }
            return Error::value(format!(
                "{} does not appear to be an IPv4 or IPv6 address",
                repr(rest)
            ));
        }
        if netloc
            .chars()
            .any(|c| url_split::NFKC_NETLOC_SEPARATORS.contains(&c))
        {
            return Error::value(format!(
                "netloc '{netloc}' contains invalid characters under NFKC normalization"
            ));
        }
        Error::value("Invalid IPv6 URL")
    })
}

impl ReleaseRedirects {
    // nisi_release_pin.py: def __init__(self)
    pub fn new() -> Self {
        Self::default()
    }

    // nisi_release_pin.py: def redirect_request(self, req, fp, code, msg, headers, newurl)
    pub fn redirect_request(
        &mut self,
        method: &str,
        has_data: bool,
        code: u16,
        newurl: &str,
    ) -> Result<String, Error> {
        if has_data || method != "GET" || !matches!(code, 301 | 302 | 303 | 307 | 308) {
            return Err(Error::value(
                "Nisi release check only follows GET redirects",
            ));
        }
        let parts = split(newurl)?;
        let host = parts.hostname();
        let port_ok = || -> Result<bool, Error> {
            let port = parts.port().map_err(|_| {
                let raw = parts.netloc.rsplit(':').next().expect("port");
                if raw.bytes().all(|b| b.is_ascii_digit()) {
                    Error::value("Port out of range 0-65535")
                } else {
                    Error::value(format!(
                        "Port could not be cast to integer value as {}",
                        repr(raw)
                    ))
                }
            })?;
            Ok(matches!(port, None | Some(443)))
        };
        if parts.scheme != "https"
            || parts.username().is_some_and(|s| !s.is_empty())
            || parts.password().is_some_and(|s| !s.is_empty())
            || !port_ok()?
            || !parts.fragment.is_empty()
            || !host.as_deref().is_some_and(|h| ASSET_HOSTS.contains(&h))
        {
            return Err(Error::value(format!(
                "Unexpected Nisi release redirect host: {}",
                host.as_deref().map_or_else(|| "None".into(), repr)
            )));
        }
        self.urls.push(newurl.into());
        Ok(newurl.replace(' ', "%20"))
    }
}

// nisi_release_pin.py: def _release_tag(urls, owner)
pub fn release_tag(urls: &[String], owner: &str) -> Result<String, Error> {
    let prefix = format!("/{owner}/nisi/releases/download/");
    let mut tags = Vec::new();
    for url in urls {
        let parts = split(url)?;
        if parts.scheme == "https" && parts.netloc == "github.com" {
            if let Some(tag) = parts
                .path
                .strip_prefix(&prefix)
                .and_then(|s| s.strip_suffix("/manifest.json"))
            {
                if tag
                    .strip_prefix('v')
                    .is_some_and(|v| version_parts(v).is_ok())
                {
                    tags.push(tag.to_string());
                }
            }
        }
    }
    if tags.len() != 1 {
        return Err(Error::value(
            "Latest Nisi release URL did not identify one stable tag",
        ));
    }
    Ok(tags.remove(0))
}

#[derive(Debug, PartialEq, Eq)]
pub struct Request {
    pub url: String,
    pub method: &'static str,
    pub headers: [(&'static str, &'static str); 3],
    pub timeout: u64,
    pub read_limit: usize,
}

pub enum Response {
    Redirect { code: u16, url: String },
    HttpError(u16),
    UrlError,
    Body { status: u16, body: Vec<u8> },
}

// nisi_release_pin.py: def _fetch_latest_release_pin(upstream)
fn http_error(code: u16) -> Error {
    if code == 404 {
        Error::value("The latest Nisi release has no manifest.json asset, so the vendored pin cannot be compared.")
    } else {
        Error::value(format!(
            "Could not download the latest Nisi manifest (HTTP {code})"
        ))
    }
}

// nisi_release_pin.py: def _fetch_latest_release_pin(upstream)
pub fn fetch_latest_release_pin(
    upstream: &str,
    mut get: impl FnMut(&Request) -> Response,
) -> Result<NisiPin, Error> {
    let owner = require_upstream(upstream)?
        .split('/')
        .next()
        .expect("owner");
    let mut redirects = ReleaseRedirects::new();
    let mut visited = BTreeMap::new();
    let mut request = Request {
        url: format!("https://github.com/{owner}/nisi/releases/latest/download/manifest.json"),
        method: "GET",
        headers: [
            ("Accept", "application/octet-stream, application/json"),
            ("Accept-Encoding", "identity"),
            ("User-Agent", "agiw-suite-nisi-pin-check"),
        ],
        timeout: 30,
        read_limit: MAX_MANIFEST_BYTES + 1,
    };
    let body = loop {
        match get(&request) {
            Response::Redirect { code, url } => {
                request.url = redirects.redirect_request(request.method, false, code, &url)?;
                if visited.len() >= MAX_REDIRECTIONS
                    || visited.get(&url).copied().unwrap_or(0) >= MAX_REPEATS
                {
                    return Err(http_error(code));
                }
                *visited.entry(url).or_insert(0) += 1;
            }
            Response::HttpError(code) => return Err(http_error(code)),
            Response::UrlError => {
                return Err(Error::value("Could not download the latest Nisi manifest"))
            }
            Response::Body { status: 200, body } => break body,
            Response::Body { status, .. } => {
                return Err(Error::value(format!(
                    "Latest Nisi release manifest request returned HTTP {status}"
                )))
            }
        }
    };
    if body.len() > MAX_MANIFEST_BYTES {
        return Err(Error::value("Nisi release manifest is too large"));
    }
    let tag = release_tag(&redirects.urls, owner)?;
    let latest = pin_from_manifest_bytes(&body)?;
    if tag != format!("v{}", latest.version) {
        return Err(Error::value(format!(
            "Latest Nisi release tag {tag} does not match manifest version {}",
            latest.version
        )));
    }
    if upstream_from_manifest(&body)? != upstream {
        return Err(Error::value(
            "Latest Nisi release manifest is not from the pinned upstream",
        ));
    }
    Ok(latest)
}

// nisi_release_pin.py: def main(argv=None)
pub fn main(
    argv: &[String],
    columns: Option<&str>,
    get: impl FnMut(&Request) -> Response,
) -> Parsed {
    let parser = ArgumentParser::new("nisi_release_pin.py", Some(DESCRIPTION));
    if let exit @ Parsed::Exit { .. } = parser.parse_args(argv, columns) {
        return exit;
    }
    let check = || -> Result<String, Error> {
        let source = bundle_nisi::source();
        let bytes = bundle_nisi::read(&source.join("manifest.json"))?;
        let pin = vendored_pin(bundle_nisi::MANIFEST_SHA256, &bytes)?;
        let upstream = upstream_from_manifest(&bytes)?;
        let verified = bundle_nisi::verify(&source)?;
        if verified.get("version") != Some(&Value::string(&pin.version)) {
            return Err(Error::value(
                "bundle_nisi.verify version does not match the pinned manifest",
            ));
        }
        compare_nisi_pin(&pin, &fetch_latest_release_pin(&upstream, get)?, &upstream)?;
        Ok(format!(
            "Vendored Nisi {} matches the latest {upstream} release (manifest SHA-256 {}).\n",
            pin.version, pin.manifest_sha256
        ))
    };
    match check() {
        Ok(stdout) => Parsed::Exit {
            code: 0,
            stdout,
            stderr: String::new(),
        },
        Err(error) => Parsed::Exit {
            code: 1,
            stdout: String::new(),
            stderr: error.message + "\n",
        },
    }
}
