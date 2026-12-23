use super::policy::MAX_LINK_HOPS;
use super::{link_key, python_str, symlink_target, Member, PyStr, Rc};
use std::collections::HashMap;
use std::io;

fn target(member: &Member) -> Rc<PyStr> {
    if member.kind == b'1' {
        member.link.clone()
    } else {
        symlink_target(member)
    }
}

pub(super) struct Links {
    terminal: Vec<Option<usize>>,
    too_deep: bool,
}

impl Links {
    // TarFile._find_link_target uses the last matching previous member for
    // hard links and the last match anywhere in the archive for symlinks.
    // Propagate terminal indices backwards once, even for unrelated links.
    // This avoids recursive extraction and repeated scans of the archive.
    pub fn new(entries: &[Member]) -> Self {
        let is_link = |m: &Member| matches!(m.kind, b'1' | b'2');
        if !entries.iter().any(is_link) {
            return Self {
                terminal: Vec::new(),
                too_deep: false,
            };
        }
        let mut names = HashMap::<String, usize>::new();
        let mut incoming = vec![Vec::new(); entries.len()];
        let mut pending = Vec::new();
        let mut terminal = vec![None; entries.len()];
        for (index, member) in entries.iter().enumerate() {
            if member.kind == b'1' {
                if let Some(&previous) = names.get(&link_key(&member.link)) {
                    incoming[previous].push(index);
                } else {
                    pending.push((index, 1));
                }
            } else if member.kind != b'2' {
                pending.push((index, 0));
            }
            names.insert(link_key(&member.name), index);
        }
        for (index, member) in entries.iter().enumerate().filter(|(_, m)| m.kind == b'2') {
            if let Some(&dest) = names.get(&link_key(&symlink_target(member))) {
                incoming[dest].push(index);
            } else {
                pending.push((index, 1));
            }
        }
        let mut too_deep = false;
        while let Some((index, hops)) = pending.pop() {
            too_deep |= hops > MAX_LINK_HOPS;
            let end = terminal[index].unwrap_or(index);
            terminal[index] = Some(end);
            for &source in &incoming[index] {
                terminal[source] = Some(end);
                pending.push((source, hops + 1));
            }
        }
        // A component with no terminal contains a cycle.
        Self { terminal, too_deep }
    }

    pub fn validate(&self) -> io::Result<()> {
        if self.terminal.contains(&None) {
            return Err(io::Error::other("cyclic tar link"));
        }
        if self.too_deep {
            return Err(io::Error::other(format!(
                "tar link chain exceeds {MAX_LINK_HOPS} hops"
            )));
        }
        Ok(())
    }

    // Preserve Python's KeyError for a dangling script link, including the
    // original spelling of the last target. Unrelated missing targets do
    // not cause Python to extract anything.
    pub fn resolve<'a>(&self, entries: &'a [Member], index: usize) -> io::Result<&'a Member> {
        let Some(end) = self.terminal.get(index) else {
            return Ok(&entries[index]);
        };
        let member = &entries[end.ok_or_else(|| io::Error::other("cyclic tar link"))?];
        if matches!(member.kind, b'1' | b'2') {
            let error = format!(
                "linkname {} not found",
                python_str::repr(target(member).as_ref())
            );
            return Err(io::Error::other(format!(
                "KeyError: {}",
                python_str::repr(&error)
            )));
        }
        Ok(member)
    }
}
