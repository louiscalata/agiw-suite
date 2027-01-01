use super::storage::{
    identity_or_damaged, is_reparse, quarantine_trust_record, secret_kind, win_check_private,
    IDENTITY_BACKUP, IDENTITY_FILE, STORAGE_LOCK,
};
use super::{lower_hex, Error};
use crate::json::Value;
use crate::python_casefold::casefold;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

pub const REG_SZ: u32 = 1;
pub const SEAL_PREFIX: &str = "dpapi1:";
const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub trait Registry {
    // peer_link.py: def _gen_get(node)
    fn query(&mut self, node: &str) -> Result<(Value, u32), Error>;
    // peer_link.py: def _gen_set(node, generation)
    fn set(&mut self, node: &str, generation: &str, kind: u32) -> Result<(), Error>;
    // peer_link.py: def _gen_revoke_all()
    fn name_at(&mut self, index: usize) -> Result<Option<String>, Error>;
    // peer_link.py: def _gen_delete(node)
    fn delete(&mut self, node: &str) -> Result<(), Error>;
}

// peer_link.py: def _gen_get(node)
pub fn gen_get(registry: &mut impl Registry, node: &str) -> Result<Option<String>, Error> {
    match registry.query(node) {
        Ok((value, REG_SZ)) => Ok(value
            .as_str()
            .filter(|s| lower_hex(s, 32))
            .map(str::to_owned)),
        Ok(_) => Ok(None),
        Err(e) if e.code == "FILENOTFOUNDERROR" => Ok(None),
        Err(e) => Err(e),
    }
}

// peer_link.py: def _gen_set(node, generation)
pub fn gen_set(registry: &mut impl Registry, node: &str, generation: &str) -> Result<(), Error> {
    registry.set(node, generation, REG_SZ)
}

// peer_link.py: def _gen_revoke_all()
pub fn gen_revoke_all(registry: &mut impl Registry) -> Result<(), Error> {
    revoke_matching(registry, None)
}

fn revoke_matching(registry: &mut impl Registry, node: Option<&str>) -> Result<(), Error> {
    let mut index = 0;
    let mut next = match registry.name_at(index) {
        Err(e) if e.code == "FILENOTFOUNDERROR" => return Ok(()),
        result => result?,
    };
    while let Some(name) = next {
        if node.is_none_or(|peer| {
            name.rsplit(':')
                .next()
                .unwrap_or_default()
                .eq_ignore_ascii_case(peer)
        }) {
            registry.delete(&name)?;
            index = 0;
        } else {
            index += 1;
        }
        next = registry.name_at(index)?;
    }
    Ok(())
}

// peer_link.py: def _gen_delete(node)
pub fn gen_delete(registry: &mut impl Registry, node: &str) -> Result<(), Error> {
    match registry.delete(node) {
        Err(e) if e.code == "FILENOTFOUNDERROR" => Ok(()),
        result => result,
    }
}

fn revoke_generation(registry: &mut impl Registry, state: &Path, node: &str) -> Result<(), Error> {
    let identity = match identity_or_damaged(&state.join(IDENTITY_FILE))? {
        None => identity_or_damaged(&state.join(IDENTITY_BACKUP))?,
        found => found,
    };
    let Some((local, _)) = identity else {
        return revoke_matching(registry, Some(node));
    };
    let name = format!("{local}:{node}");
    if let Some(current) = gen_get(registry, &name)? {
        if gen_get(registry, node)?.as_ref() == Some(&current) {
            gen_delete(registry, node)?;
        }
        return gen_delete(registry, &name);
    }
    gen_delete(registry, node)
}

// peer_link.py: def _seal(secret, purpose)
pub fn seal(
    secret: &(impl crate::json::text::Text + ?Sized),
    purpose: &(impl crate::json::text::Text + ?Sized),
    protect: impl FnOnce(&[u8], &[u8]) -> Result<Vec<u8>, Error>,
) -> Result<String, Error> {
    let raw = protect(
        &super::client::encode(secret, true)?,
        &super::client::encode(purpose, true)?,
    )?;
    let mut encoded = SEAL_PREFIX.to_owned();
    append_base64(&mut encoded, &raw);
    Ok(encoded)
}

// brand/build-icons.py: def main()
pub(crate) fn append_base64(encoded: &mut String, raw: &[u8]) {
    for chunk in raw.chunks(3) {
        let mut bytes = [0; 4];
        bytes[1..=chunk.len()].copy_from_slice(chunk);
        let block = u32::from_be_bytes(bytes);
        for i in 0..4 {
            encoded.push(if i > chunk.len() {
                '='
            } else {
                char::from(BASE64[((block >> (18 - 6 * i)) & 63) as usize])
            });
        }
    }
}

// peer_link.py: def _unseal(stored, purpose)
fn decode(text: &str) -> Option<Vec<u8>> {
    let body = text.trim_end_matches('=');
    if !text.len().is_multiple_of(4) || text.len() - body.len() > 2 {
        return None;
    }
    let mut raw = Vec::new();
    let mut bits = 0;
    let mut pending = 0u16;
    for byte in body.bytes() {
        let digit = BASE64.iter().position(|b| *b == byte)?;
        pending = (pending << 6) | digit as u16;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            raw.push((pending >> bits) as u8);
        }
    }
    Some(raw)
}

// peer_link.py: def _unseal(stored, purpose)
pub fn unseal(
    stored: &Value,
    purpose: &(impl crate::json::text::Text + ?Sized),
    unprotect: impl FnOnce(&[u8], &[u8]) -> Result<Vec<u8>, Error>,
) -> Result<String, Error> {
    let sealed = stored
        .as_pystr()
        .filter(|text| text.starts_with(SEAL_PREFIX))
        .ok_or_else(|| {
            Error::new(
                "LOOSESECRET",
                "a Windows secret that is not sealed to this account is never used",
            )
        })?;
    let malformed = || Error::new("LOOSESECRET", "sealed secret is malformed");
    let raw = sealed
        .as_str()
        .and_then(|s| s.strip_prefix(SEAL_PREFIX))
        .and_then(decode)
        .ok_or_else(malformed)?;
    let bytes = unprotect(&raw, &super::client::encode(purpose, true)?)?;
    if !bytes.is_ascii() {
        return Err(malformed());
    }
    Ok(String::from_utf8(bytes).expect("ASCII"))
}

pub struct Access {
    pub owner: String,
    pub allowed: Option<Vec<String>>,
}

impl Access {
    // peer_link.py: def _win_check_private(target, label, dacl=True)
    fn check(&self, me: &str, label: &str) -> Result<(), Error> {
        let sids = self
            .allowed
            .as_ref()
            .map(|entries| entries.iter().map(String::as_str).collect::<Vec<_>>());
        win_check_private(me, &self.owner, sids.as_deref(), label, true)
    }
}

pub trait Security: Registry {
    // peer_link.py: def _win_owner_and_allow_sids(target)
    fn access(&mut self, path: &Path) -> Result<Access, Error>;
    // peer_link.py: def _is_reparse(info)
    fn attributes(&mut self, path: &Path) -> Result<u32, Error>;
    // peer_link.py: def _win_restrict_dir(directory, info)
    fn tighten(&mut self, directory: &Path, sid: &str) -> Result<bool, Error>;
}

// peer_link.py: def _win_retire_exposed(directory, unconditional=False)
pub fn retire_exposed(
    backend: &mut impl Security,
    me: &str,
    directory: &Path,
    unconditional: bool,
) -> Result<(), Error> {
    let state = if directory.ends_with("trusted") {
        directory.parent().unwrap_or(directory)
    } else {
        directory
    };
    let mut stack = vec![directory.to_owned()];
    while let Some(folder) = stack.pop() {
        let entries = fs::read_dir(&folder)
            .and_then(|it| it.collect::<Result<Vec<_>, _>>())
            .map_err(|e| Error::io(&e, &folder))?;
        for entry in entries {
            let path = entry.path();
            let info = match path.symlink_metadata() {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                result => result.map_err(|e| Error::io(&e, &path))?,
            };
            if info.is_symlink() || is_reparse(backend.attributes(&path)?) {
                continue;
            }
            if info.is_dir() {
                stack.push(path);
                continue;
            }
            if !info.is_file() {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(kind) = secret_kind(name) else {
                continue;
            };
            if !unconditional
                && backend
                    .access(&path)
                    .and_then(|acl| acl.check(me, name))
                    .is_ok()
            {
                continue;
            }
            let result = if kind == "token" {
                fs::remove_file(&path).map_err(|e| Error::io(&e, &path))
            } else {
                let folded = casefold(name);
                revoke_generation(
                    backend,
                    state,
                    folded.strip_suffix(".json").expect("trust filename"),
                )?;
                quarantine_trust_record(&path)
            };
            if let Err(e) = result {
                if e.code != "FILENOTFOUNDERROR" {
                    return Err(e);
                }
            }
        }
    }
    Ok(())
}

#[derive(Default)]
pub struct Directories {
    tightened: BTreeSet<PathBuf>,
}

impl Directories {
    // peer_link.py: def _win_restrict_dir(directory, info)
    pub fn restrict_dir(
        &mut self,
        backend: &mut impl Security,
        me: &str,
        directory: &Path,
        attributes: u32,
    ) -> Result<(), Error> {
        if is_reparse(attributes) {
            return Err(Error::new(
                "PERMISSIONERROR",
                format!("{} is a reparse point", directory.display()),
            ));
        }
        let _guard = STORAGE_LOCK.lock().expect("storage lock");
        let acl = backend.access(directory)?;
        if acl.owner != me {
            return Err(Error::new(
                "PERMISSIONERROR",
                format!(
                    "{} belongs to another account ({})",
                    directory.display(),
                    acl.owner
                ),
            ));
        }
        let name = directory.file_name().unwrap_or_default().to_string_lossy();
        let private = acl.check(me, &name).is_ok();
        if private && self.tightened.contains(directory) {
            return Ok(());
        }
        if !private {
            gen_revoke_all(backend)?
        }
        retire_exposed(backend, me, directory, !private)?;
        if !backend.tighten(directory, me)? {
            return Err(Error::new(
                "PERMISSIONERROR",
                "icacls could not make the peer-link folder private",
            ));
        }
        backend.access(directory)?.check(me, &name)?;
        if !private {
            retire_exposed(backend, me, directory, true)?
        }
        self.tightened.insert(directory.to_owned());
        Ok(())
    }
}
