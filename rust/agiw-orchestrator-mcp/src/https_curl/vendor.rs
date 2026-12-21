use super::{Curl, Failure, ReadMode, Request};
use crate::nisi_release_pin::{split, ASSET_HOSTS};
use crate::vendor_sync::{Error, MANIFEST, MAX_ARCHIVE_BYTES};
use std::collections::BTreeMap;

const MAX_REDIRECTIONS: usize = 10;
const MAX_REPEATS: usize = 4;

// vendor-sync.py: def redirect_request(self, req, fp, code, msg, headers, newurl)
fn redirect_request(newurl: &str) -> Result<String, Error> {
    let parts = split(newurl).map_err(|error| Error::value(error.message))?;
    if parts.scheme != "https"
        || !parts
            .hostname()
            .is_some_and(|host| ASSET_HOSTS.contains(&host.as_str()))
    {
        return Err(Error::value("Unexpected GitHub release redirect"));
    }
    let mut url = format!("https://{}", parts.netloc);
    url.push_str(if parts.path.is_empty() {
        "/"
    } else {
        &parts.path
    });
    if !parts.query.is_empty() {
        url.push('?');
        url.push_str(&parts.query);
    }
    if !parts.fragment.is_empty() {
        url.push('#');
        url.push_str(&parts.fragment);
    }
    Ok(url)
}

impl Curl {
    // vendor-sync.py: def download(url, limit)
    pub fn download(&self, url: &str, limit: u64) -> Result<Vec<u8>, Error> {
        let failed = || Error::value(format!("Could not download {url}"));
        let oversized = || {
            if url.rsplit('/').next() == Some(MANIFEST) {
                Error::value("Release manifest too large")
            } else {
                Error::value("Archive size or SHA-256 mismatch")
            }
        };
        if limit > MAX_ARCHIVE_BYTES {
            return Err(failed());
        }
        let limit = usize::try_from(limit + 1).map_err(|_| failed())?;
        let mut target = redirect_request(url).map_err(|_| failed())?;
        let mut visited = BTreeMap::new();
        loop {
            let request = Request {
                url: &target,
                headers: &[],
                body: None,
                seconds: 30.0,
                limit,
            };
            let reply = self
                .transfer(request, ReadMode::Prefix)
                .map_err(|error| match error {
                    Failure::TooLarge => oversized(),
                    Failure::ReadTimeout => Error {
                        class: "TimeoutError",
                        message: "timed out".into(),
                    },
                    Failure::Timeout | Failure::Network => failed(),
                })?;
            match reply.status {
                200..=299 => return reply.body.ok_or_else(oversized),
                301 | 302 | 303 | 307 | 308 if !reply.location.is_empty() => {
                    target = redirect_request(&reply.location)?;
                    if visited.len() >= MAX_REDIRECTIONS {
                        return Err(failed());
                    }
                    let repeats = visited.entry(target.clone()).or_insert(0);
                    if *repeats >= MAX_REPEATS {
                        return Err(failed());
                    }
                    *repeats += 1;
                }
                _ => return Err(failed()),
            }
        }
    }
}
