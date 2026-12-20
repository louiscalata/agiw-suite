use super::{io_cli, PeerResult};
use crate::inference_collect::{check_request_ascii, read_body};
use crate::peer_link::{client::response_head, Error};
use crate::python_str::repr;
use crate::url_split::urlsplit;
use std::io::{BufReader, Read};
use std::time::Duration;

// peer_link.py: def read(path)
pub fn read_models(stream: impl Read, path: &str, limit: usize) -> PeerResult<Vec<u8>> {
    let mut reader = BufReader::new(stream);
    let (_, status, reason, headers) = response_head(&mut reader).map_err(|error| {
        if error.code == "TIMEOUTERROR" {
            Error::new("TIMEOUTERROR", "timed out")
        } else {
            error
        }
    })?;
    if !(200..300).contains(&status) {
        return Err(Error::new(
            "HTTPERROR",
            format!("HTTP Error {status}: {reason}"),
        ));
    }
    let Some(max) = limit.checked_sub(1) else {
        return Ok(Vec::new());
    };
    read_body(&mut reader, i32::from(status), &headers, max, false).map_err(|error| {
        if error.code != "PROBEERROR" {
            return Error::new(error.code, error.message);
        }
        match error.message.as_str() {
            Some("oversize") => Error::value(format!("{path} reply too large")),
            Some("incomplete_body") => Error::new("INCOMPLETEREAD", "IncompleteRead(0 bytes read)"),
            Some("timeout") => Error::new("TIMEOUTERROR", "timed out"),
            _ => Error::new("OSERROR", error.message),
        }
    })
}

// peer_link.py: def lmstudio_status(base, host)
pub(super) fn fetch_lmstudio(url: &str, timeout: Duration, limit: usize) -> PeerResult<Vec<u8>> {
    let parts = urlsplit(url).map_err(|_| Error::value("Invalid IPv6 URL"))?;
    if parts.scheme.is_empty() {
        return Err(Error::value(format!("unknown url type: {}", repr(url))));
    }
    if parts.scheme != "http" {
        return Err(Error::new(
            "URLERROR",
            format!("<urlopen error unknown url type: {}>", parts.scheme),
        ));
    }
    let host = parts
        .hostname()
        .filter(|host| !host.is_empty())
        .ok_or_else(|| Error::new("URLERROR", "<urlopen error no host given>"))?;
    let port = parts
        .port()
        .map_err(|_| {
            let service = parts.netloc.rsplit_once(':').map_or("", |(_, s)| s);
            Error::new("INVALIDURL", format!("nonnumeric port: {}", repr(service)))
        })?
        .unwrap_or(80);
    let mut target = if parts.path.is_empty() {
        "/".to_owned()
    } else {
        parts.path
    };
    if !parts.query.is_empty() {
        target.push('?');
        target.push_str(&parts.query);
    }
    for value in [parts.netloc.as_str(), target.as_str()] {
        if let Some(ch) = value.chars().find(|c| *c <= ' ' || *c == '\u{7f}') {
            return Err(Error::new(
                "INVALIDURL",
                format!(
                    "URL can't contain control characters. {} (found at least {})",
                    repr(value),
                    repr(&ch.to_string())
                ),
            ));
        }
    }
    check_request_ascii(&target, 4).map_err(|e| Error::new(e.code, e.message))?;
    let stream = crate::http_client::send_get(&host, &parts.netloc, port, &target, &[], timeout)
        .map_err(|error| {
            let issue = io_cli(error);
            Error::new(
                "URLERROR",
                crate::json::PyStr::from("<urlopen error ") + &issue.message + ">",
            )
        })?;
    let path = if url.ends_with("/api/v0/models") {
        "/api/v0/models"
    } else {
        "/v1/models"
    };
    read_models(stream, path, limit)
}
