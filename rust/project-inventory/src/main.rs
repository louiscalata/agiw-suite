#![deny(warnings)]

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, PartialEq)]
struct Tally {
    bytes: u64,
    files: u64,
    newest: u64,
}

#[derive(Debug, PartialEq)]
struct GitState {
    remote: String,
    branch: String,
    dirty: u64,
    ahead: u64,
    upstream: bool,
}

fn tally(path: &Path) -> Tally {
    let meta = fs::symlink_metadata(path).expect(&path.display().to_string());
    let modified = meta
        .modified()
        .expect(&path.display().to_string())
        .duration_since(UNIX_EPOCH)
        .expect(&path.display().to_string())
        .as_secs();
    if !meta.is_dir() {
        return Tally { bytes: meta.len(), files: 1, newest: modified };
    }
    fs::read_dir(path)
        .expect(&path.display().to_string())
        .map(|entry| tally(&entry.expect(&path.display().to_string()).path()))
        .fold(Tally { bytes: 0, files: 0, newest: modified }, |sum, part| Tally {
            bytes: sum.bytes + part.bytes,
            files: sum.files + part.files,
            newest: sum.newest.max(part.newest),
        })
}

fn git_dir(path: &Path, host_root: &str, root: &Path) -> PathBuf {
    let dot_git = path.join(".git");
    if dot_git.is_dir() {
        return dot_git;
    }
    let link = fs::read_to_string(&dot_git).expect(&dot_git.display().to_string());
    let target = link
        .trim()
        .strip_prefix("gitdir: ")
        .expect(&dot_git.display().to_string());
    match target.strip_prefix(host_root) {
        Some(rest) => root.join(rest.trim_start_matches('/')),
        None => path.join(target),
    }
}

fn git(path: &Path, dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["-c", "safe.directory=*"])
        .arg(format!("--git-dir={}", dir.display()))
        .arg(format!("--work-tree={}", path.display()))
        .args(args)
        .output()
        .expect(&path.display().to_string())
}

fn git_status(path: &Path, dir: &Path) -> String {
    let output = git(path, dir, &["status", "--porcelain=v2", "--branch"]);
    assert!(
        output.status.success(),
        "{} {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect(&path.display().to_string())
}

fn git_remote(path: &Path, dir: &Path) -> String {
    let output = git(path, dir, &["config", "--get", "remote.origin.url"]);
    String::from_utf8(output.stdout)
        .expect(&path.display().to_string())
        .trim()
        .to_string()
}

fn parse_status(remote: String, status: &str) -> GitState {
    let header = |key: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .unwrap_or("")
            .to_string()
    };
    let ahead = header("# branch.ab +")
        .split_whitespace()
        .next()
        .unwrap_or("0")
        .parse()
        .expect(status);
    GitState {
        remote,
        branch: header("# branch.head "),
        dirty: status.lines().filter(|line| !line.starts_with('#')).count() as u64,
        ahead,
        upstream: !header("# branch.upstream ").is_empty(),
    }
}

fn is_stale(newest: u64, now: u64, days: u64, git: &Option<GitState>) -> bool {
    let old = now.saturating_sub(newest) >= days * 86_400;
    old && git.as_ref().map_or(true, |state| state.dirty == 0 && state.ahead == 0 && state.upstream)
}

fn main() {
    let args: Vec<String> = env::args().collect();
    assert!(args.len() >= 5, "usage: project-inventory <root> <host-root> <stale-days> <term>...");
    let root = Path::new(&args[1]);
    let host_root = args[2].as_str();
    let days: u64 = args[3].parse().expect(&args[3]);
    let terms: Vec<String> = args[4..].iter().map(|term| term.to_lowercase()).collect();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_secs();
    println!("name\tbytes\tfiles\tnewest\tremote\tbranch\tdirty\tahead\tstale");
    let mut entries: Vec<_> = fs::read_dir(root)
        .expect(&args[1])
        .map(|entry| entry.expect(&args[1]).path())
        .collect();
    entries.sort();
    for path in entries {
        let name = path.file_name().expect(&args[1]).to_string_lossy().to_string();
        let git = path
            .join(".git")
            .exists()
            .then(|| git_dir(&path, host_root, root))
            .map(|dir| parse_status(git_remote(&path, &dir), &git_status(&path, &dir)));
        let remote = git.as_ref().map_or(String::new(), |state| state.remote.clone());
        let haystack = format!("{} {}", name, remote).to_lowercase();
        if !terms.iter().any(|term| haystack.contains(term.as_str())) {
            continue;
        }
        let sum = tally(&path);
        let stale = is_stale(sum.newest, now, days, &git);
        let (branch, dirty, ahead) = git.as_ref().map_or((String::new(), 0, 0), |state| {
            (state.branch.clone(), state.dirty, state.ahead)
        });
        println!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            name, sum.bytes, sum.files, sum.newest, remote, branch, dirty, ahead, stale
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_branch_ahead_and_dirty() {
        let status = "# branch.oid abc\n# branch.head main\n# branch.upstream origin/main\n# branch.ab +2 -0\n1 .M N... 100644 100644 100644 a b f.rs\n? new.txt\n";
        assert_eq!(
            parse_status("r".into(), status),
            GitState { remote: "r".into(), branch: "main".into(), dirty: 2, ahead: 2, upstream: true }
        );
    }

    #[test]
    fn no_upstream_counts_zero_ahead() {
        let state = parse_status(String::new(), "# branch.head x\n");
        assert_eq!(state.ahead, 0);
        assert_eq!(state.dirty, 0);
        assert!(!state.upstream);
    }

    #[test]
    fn stale_needs_age_and_clean_tree() {
        let state = |dirty, upstream| Some(GitState { remote: String::new(), branch: String::new(), dirty, ahead: 0, upstream });
        let clean = state(0, true);
        let dirty = state(1, true);
        let local_only = state(0, false);
        let day = 86_400;
        assert!(is_stale(0, 30 * day, 14, &None));
        assert!(is_stale(0, 30 * day, 14, &clean));
        assert!(!is_stale(0, 30 * day, 14, &dirty));
        assert!(!is_stale(20 * day, 30 * day, 14, &clean));
        assert!(!is_stale(0, 30 * day, 14, &local_only));
    }

    #[test]
    fn worktree_link_maps_host_prefix() {
        let dir = env::temp_dir().join(format!("wt-{}", std::process::id()));
        fs::create_dir_all(dir.join("w")).unwrap();
        fs::write(dir.join("w/.git"), "gitdir: /Users/u/repo/.git/worktrees/w\n").unwrap();
        let mapped = git_dir(&dir.join("w"), "/Users/u", &dir);
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(mapped, dir.join("repo/.git/worktrees/w"));
    }

    #[test]
    fn tally_sums_a_tree() {
        let dir = env::temp_dir().join(format!("inv-{}", std::process::id()));
        fs::create_dir_all(dir.join("a")).unwrap();
        fs::write(dir.join("x"), b"12345").unwrap();
        fs::write(dir.join("a/y"), b"123").unwrap();
        let sum = tally(&dir);
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!((sum.bytes, sum.files), (8, 2));
    }
}
