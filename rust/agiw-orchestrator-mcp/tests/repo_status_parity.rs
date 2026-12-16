mod fuzz_support;
mod python_version;

use agiw_orchestrator_mcp::json;
use fuzz_support::{soup, XorShift64Star};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const CALL: &str = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"repo_status\",\"arguments\":{}}}\n";

fn repository_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root")
}

fn scratch(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "agiw-repo-status-parity-{}-{name}",
        std::process::id()
    ));
    drop(std::fs::remove_dir_all(&path));
    std::fs::create_dir_all(&path).expect("scratch root");
    path
}

fn run(mut command: Command, home: &Path) -> String {
    command
        .args([
            "--stdio",
            "--no-auth",
            "--root",
            home.join("queue").to_str().expect("UTF-8"),
            "--gh",
            "/nonexistent/gh",
        ])
        .env_clear()
        .env("PATH", std::env::var("PATH").expect("PATH"))
        .env("HOME", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut child = command.spawn().expect("spawn server");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(CALL.as_bytes())
        .expect("feed server");
    let output = child.wait_with_output().expect("server output");
    assert!(
        output.status.success(),
        "server exited with {:?}",
        output.status
    );
    String::from_utf8(output.stdout).expect("UTF-8")
}

fn python_server() -> Command {
    let mut command = Command::new("python3");
    let bootstrap = "import sys; sys.path.insert(0, sys.argv.pop(1)); from agiw.orchestrator_mcp import main; raise SystemExit(main())";
    command.args([
        "-I",
        "-B",
        "-c",
        bootstrap,
        repository_root().to_str().expect("UTF-8"),
    ]);
    command
}

fn rust_server() -> Command {
    Command::new(env!("CARGO_BIN_EXE_agiw-orchestrator"))
}

fn quoted(rng: &mut XorShift64Star) -> String {
    let mut out = String::new();
    json::encode_basestring_ascii(&soup(rng, 4), &mut out);
    out
}

fn leaf(rng: &mut XorShift64Star) -> String {
    match rng.below(10) {
        0 => "null".to_string(),
        1 => "true".to_string(),
        2 => format!("{}", rng.next_u64()),
        3 => "-0.0".to_string(),
        4 => "1e400".to_string(),
        5 => "NaN".to_string(),
        6 => "\"\\ud83d\\ude00\"".to_string(),
        7 => format!("\"{}\"", "\u{e9}\u{1f600}"),
        _ => quoted(rng),
    }
}

fn value(rng: &mut XorShift64Star, depth: usize) -> String {
    if depth == 0 || rng.below(3) == 0 {
        return leaf(rng);
    }
    let count = rng.below(4);
    if rng.below(2) == 0 {
        let items: Vec<String> = (0..count).map(|_| value(rng, depth - 1)).collect();
        format!("[{}]", items.join(","))
    } else {
        let items: Vec<String> = (0..count)
            .map(|_| format!("{}:{}", quoted(rng), value(rng, depth - 1)))
            .collect();
        format!("{{{}}}", items.join(","))
    }
}

fn document(rng: &mut XorShift64Star) -> Vec<u8> {
    let schema = [
        "\"agiw.repo-compare.v1\"",
        "\"agiw.repo-status.v1\"",
        "1",
        "null",
    ][rng.below(4)];
    let body = format!(
        "{{\"schema\":{schema},\"machines\":{},\"repos\":{},\"needs_attention\":[],\"branch_differences\":{}}}",
        value(rng, 3),
        value(rng, 4),
        value(rng, 3)
    );
    match rng.below(14) {
        0 => b"\xef\xbb\xbf"
            .iter()
            .copied()
            .chain(body.into_bytes())
            .collect(),
        1 => body.replacen('{', "{\"schema\":\"x\",", 1).into_bytes(),
        2 => body
            .replacen('}', ",\"schema\":\"agiw.repo-compare.v1\"}", 1)
            .into_bytes(),
        3 => format!("{body} trailing").into_bytes(),
        4 => format!("[{body}]").into_bytes(),
        5 => b"\xff\xfe".to_vec(),
        6 => format!("{}{body}{}", "[".repeat(20000), "]".repeat(20000)).into_bytes(),
        7 => format!(
            "{{\"schema\":\"agiw.repo-compare.v1\",\"n\":{}}}",
            "9".repeat(4301)
        )
        .into_bytes(),
        8 => format!(" \n{body}\t").into_bytes(),
        _ => body.into_bytes(),
    }
}

fn place(rng: &mut XorShift64Star, home: &Path) -> &'static str {
    let state = home.join(".local/state/agiw");
    std::fs::create_dir_all(&state).expect("state directory");
    let target = state.join("repos-compare.json");
    match rng.below(20) {
        0 => "missing",
        1 => {
            std::fs::create_dir_all(&target).expect("directory in place of the file");
            "directory"
        }
        2 => {
            let mut big = b"{\"schema\":\"agiw.repo-compare.v1\",\"pad\":\"".to_vec();
            big.resize(4 * 1024 * 1024, b'a');
            big.extend_from_slice(b"\"}");
            std::fs::write(&target, big).expect("oversize file");
            "oversize"
        }
        _ => {
            std::fs::write(&target, document(rng)).expect("snapshot file");
            "document"
        }
    }
}

#[test]
fn rust_repo_status_matches_python() {
    python_version::require_python();
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0xA61F_0F0C, |s| s.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(240, |s| s.parse().expect("cases"));
    let mut rng = XorShift64Star::new(seed);
    let mut differences = Vec::new();
    let mut successes = 0;
    for index in 0..count {
        let home = scratch(&format!("{index}"));
        let kind = place(&mut rng, &home);
        let python = run(python_server(), &home);
        let rust = run(rust_server(), &home);
        if python.contains("\"isError\": false") || python.contains("\"isError\":false") {
            successes += 1;
        }
        if python != rust {
            differences.push(format!(
                "#{index} {kind}\n  python {python}\n  rust   {rust}"
            ));
        }
        drop(std::fs::remove_dir_all(&home));
    }
    assert!(successes > 0, "corpus must reach a valid snapshot");
    assert!(
        differences.is_empty(),
        "{} of {count} responses differ (seed {seed}):\n{}",
        differences.len(),
        differences.join("\n")
    );
}
