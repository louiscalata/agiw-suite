mod fuzz_support;
mod leaf_oracle;
mod python_version;

use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use agiw_orchestrator_mcp::local_callers::{
    endpoint, listeners, parse, validate_output, CallerError, CommandOutput, LocalCallers,
};
use agiw_orchestrator_mcp::{
    ip_address, mem_guard_common, process, py_int, python_str, telemetry_records,
};
use fuzz_support::{soup, XorShift64Star};
use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;

const ORACLE: &str = r#"
import json, sys
from types import SimpleNamespace
sys.path.insert(0, sys.argv[1])
import local_callers as lc

def result(fields):
    if fields is None:
        raise PermissionError("denied")
    code, out, err = fields
    return SimpleNamespace(returncode=code, stdout=out, stderr=err)

def samples(ticks):
    def runner(args, **kwargs):
        nonlocal now
        calls.append([args, kwargs["timeout"]])
        now += cost
        return result(listen if "-sTCP:LISTEN" in args else established)
    def executable(pid):
        calls.append(pid)
        return next(paths)
    feed = lc.LocalCallers(runner, clock=lambda: now, executable=executable)
    answers = []
    for now, models, port, owner, known, listen, established, paths, cost in ticks:
        calls = []
        paths = iter(paths)
        listener = tuple(owner) if isinstance(owner, list) else owner
        value = feed.sample(models, port=port, listener=listener, activity_known=known)
        answers.append([value, calls])
    return answers

def run(kind, args):
    if kind == "endpoint":
        return lc._endpoint(*args)
    if kind == "listeners":
        return sorted(lc._listeners(*args))
    if kind == "parse":
        output, pids, port, wildcard = args
        return lc.parse(output, set(pids), port, wildcard=wildcard)
    if kind == "bounded_command":
        from telemetry import _bounded_command
        return _bounded_command(args, ok_codes=(0, 1), merge_stderr=True)
    if kind == "pids":
        state, port, deadline, fields = args
        feed = lc.LocalCallers(lambda *a, **kw: result(fields), clock=lambda: 0.0)
        return feed._pids(state, port, deadline)
    if kind == "sample":
        return samples(args)
    raise AssertionError(kind)

for line in sys.stdin:
    kind, args = json.loads(line)
    try:
        answer = run(kind, args)
    except (ValueError, OSError) as exc:
        answer = {"error": type(exc).__name__.upper(), "detail": str(exc)}
    print(json.dumps(answer, sort_keys=True, separators=(",", ":")))
"#;

#[derive(Default)]
struct Cases {
    input: String,
    answers: Vec<String>,
}

impl Cases {
    // local_callers.py: def parse(output: str, server_pids: set[int], port: int, *, wildcard=False) -> list[dict[str, Any]] | None
    fn add(&mut self, kind: &str, args: Vec<Value>, answer: Value) {
        let case = Value::Array(vec![Value::string(kind), Value::Array(args)]);
        self.input
            .push_str(&json::dumps(&case, json::DUMPS_COMPACT));
        self.input.push('\n');
        self.answers
            .push(json::dumps(&answer, json::DUMPS_COMPACT_SORTED));
    }

    // local_callers.py: def parse(output: str, server_pids: set[int], port: int, *, wildcard=False) -> list[dict[str, Any]] | None
    fn compare(self) {
        leaf_oracle::compare(ORACLE, &self.input, self.answers);
    }
}

// local_callers.py: def parse(output: str, server_pids: set[int], port: int, *, wildcard=False) -> list[dict[str, Any]] | None
fn corpus() -> (XorShift64Star, usize) {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_A61F, |s| s.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(500, |s| s.parse().expect("cases"));
    (XorShift64Star::new(seed), count)
}

// local_callers.py: def _pids(self, state: str, port: int, deadline: float) -> str
fn outcome<T>(result: Result<T, CallerError>, convert: impl FnOnce(T) -> Value) -> Value {
    match result {
        Ok(value) => convert(value),
        Err(CallerError(kind, detail)) => Value::object(vec![
            ("error", Value::string(kind)),
            ("detail", Value::string(detail)),
        ]),
    }
}

const HOSTS: &[&str] = &[
    "127.0.0.1",
    "127.255.255.255",
    "0.0.0.0",
    "192.0.2.4",
    "2001:db8::2",
    "[::]",
    "[::1]",
    "[::1%en0]",
    "[::ffff:127.0.0.2]",
    "[::ffff:0.0.0.0]",
    "[FE80:0:0:0:0:0:0:A%en0]",
    "::127.0.0.1",
    "[::%lo0]",
    "[2001:0:0:1:0:0:1:1]",
];

#[test]
// local_callers.py: def _endpoint(value: str) -> tuple[str, int] | None
fn endpoints_and_listeners_match_python() {
    python_version::require_python();
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    let mut values = Vec::new();
    for host in HOSTS.iter().chain(&[
        "*",
        "localhost",
        "",
        "[[127.0.0.1]]",
        "127.1",
        "127.00.0.1",
        "1.2.3.256",
        "[::1%]",
        "[::%x%y]",
        "[::%a/b]",
        "[::1",
        "1::2::3",
        " [::1]",
        ":::",
    ]) {
        for port in [
            "", "0", "1", "004321", "4321", "65535", "65536", "１２", "+1", "1_0", "9 ",
        ] {
            values.push(format!("{host}:{port}"));
        }
    }
    for size in [json::INT_MAX_STR_DIGITS, json::INT_MAX_STR_DIGITS + 1] {
        values.push(format!("[::1]:{}4321", "0".repeat(size - 4)));
    }
    for _ in 0..count {
        let host = rng.choice(HOSTS);
        let n = rng.below(70000);
        let junk = soup(&mut rng, 4);
        values.push(match rng.below(5) {
            0 => format!("{host}:{n}"),
            1 => format!("[::{n:x}%{junk}]:4321"),
            2 => format!("{host}{junk}:4321"),
            3 => format!("{host}:{junk}"),
            _ => junk,
        });
    }
    for text in values {
        let answer = endpoint(&text).map_or(Value::Null, |(host, port)| {
            Value::Array(vec![Value::string(host), Value::integer(port.into())])
        });
        cases.add("endpoint", vec![Value::string(&text)], answer);
        let pid = rng.choice(&[
            "0",
            "-1",
            "٣",
            "1",
            "008",
            "9",
            "2147483648",
            "0000000000000000000000009",
        ]);
        let sep = rng.choice(&["\n", "\r\n", "\r", "\u{1c}", "\u{2028}"]);
        let listing = format!(
            "p982{sep}n{text}{sep}p{pid}{sep}n*:4321{sep}pbad{sep}n*:4321\np42\nn[::]:4321\n"
        );
        listener_case(&mut cases, &listing);
    }
    for size in [100, json::INT_MAX_STR_DIGITS, json::INT_MAX_STR_DIGITS + 1] {
        listener_case(&mut cases, &format!("p{}\nn*:4321\n", "8".repeat(size)));
    }
    cases.compare();
}

// local_callers.py: def _listeners(output: str, port: int) -> set[int]
fn listener_case(cases: &mut Cases, listing: &str) {
    let answer = outcome(listeners(listing, 4321), |pids| {
        let mut ordered: Vec<_> = pids.into_iter().collect();
        ordered.sort_by_key(String::len);
        Value::Array(ordered.into_iter().map(Value::Integer).collect())
    });
    cases.add(
        "listeners",
        vec![Value::string(listing), Value::integer(4321)],
        answer,
    );
}

// local_callers.py: def parse(output: str, server_pids: set[int], port: int, *, wildcard=False) -> list[dict[str, Any]] | None
fn parse_case(cases: &mut Cases, listing: &str, servers: &[i128], port: u16) {
    let pids: BTreeSet<_> = servers.iter().map(i128::to_string).collect();
    for wildcard in [false, true] {
        let answer = outcome(parse(listing, &pids, port, wildcard), |v| {
            v.map_or(Value::Null, Value::Array)
        });
        cases.add(
            "parse",
            vec![
                Value::string(listing),
                Value::Array(servers.iter().copied().map(Value::integer).collect()),
                Value::integer(port.into()),
                Value::Bool(wildcard),
            ],
            answer,
        );
    }
}

// local_callers.py: def parse(output: str, server_pids: set[int], port: int, *, wildcard=False) -> list[dict[str, Any]] | None
fn connection(pid: &str, name: &str, client_port: usize) -> String {
    format!("p982\ncServer\nn127.0.0.1:4321->127.0.0.1:{client_port}\np{pid}\nc{name}\nn127.0.0.1:{client_port}->127.0.0.1:4321\n")
}

#[test]
// local_callers.py: def parse(output: str, server_pids: set[int], port: int, *, wildcard=False) -> list[dict[str, Any]] | None
fn socket_pairs_and_grouping_match_python() {
    python_version::require_python();
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    let pair = connection("9", "Café", 50123);
    for listing in [
        "",
        "n",
        "p0",
        "p-1",
        "p９",
        "cfoo\np42\nn->",
        "p2\nn127.0.0.1:1->127.0.0.1:2->127.0.0.1:3",
        "p2\nn127.0.0.1:1->127.0.0.1:0",
        "p982\nn127.0.0.1:4321->127.0.0.1:5",
        "p2\nn192.0.2.1:33->203.0.113.1:4321",
        "p2\nn192.0.2.1:33->203.0.113.1:4321\nn203.0.113.1:5->192.0.2.2:6",
        "p982\nn[::1]:4321->[::1]:5\np7\nn0:0:0:0:0:0:0:1:05->[::1]:04321",
        "p982\nn[::1%en0]:4321->[::1]:5\np7\nn[::1]:5->[::1%en1]:4321",
        &pair,
        &pair.repeat(2),
        &format!("{pair}{}", connection("12", "other", 50123)),
        &format!("{pair}{}", connection("09", "replacement", 50123)),
        &format!(
            "{pair}{}{}{}",
            connection("9", "Café", 50124),
            connection("11", "CAFÉ", 50125),
            connection("23", "A", 50126)
        ),
        &format!(
            "{}{}",
            connection(&format!("1{}", "0".repeat(39)), "Client", 50127),
            connection(&"9".repeat(39), "client", 50128)
        ),
    ] {
        parse_case(&mut cases, listing, &[982], 4321);
    }
    for name in [
        "",
        " ",
        "a\tb",
        "x\r",
        "a\0b",
        "a\u{1c}b",
        "x\u{200d}",
        " Àgent (β) ",
        &"😀".repeat(64),
        &"é".repeat(65),
    ] {
        parse_case(&mut cases, &connection("7", name, 12345), &[982], 4321);
    }
    for size in [100, json::INT_MAX_STR_DIGITS, json::INT_MAX_STR_DIGITS + 1] {
        parse_case(
            &mut cases,
            &connection(&"9".repeat(size), "test", 12345),
            &[982],
            4321,
        );
    }
    for _ in 0..count {
        let random = 3000 + rng.below(15000) as u16;
        let port = *rng.choice(&[1, 4321, 65535, random]);
        let mut listing = String::new();
        let mut names = [
            "Node".to_owned(),
            "node".into(),
            "Code Helper".into(),
            soup(&mut rng, 8),
        ];
        names[3] = names[3].replace('\n', " ");
        for index in 0..=rng.below(5) {
            let server = rng.choice(&[982, 983]);
            let remote = rng.choice(HOSTS);
            let local = rng.choice(HOSTS);
            let id = rng.below(names.len());
            let name = &names[id];
            let pid = [9, 11, 77, 1000][id];
            let client = 50000 + index;
            let a = format!("p{server}\ncServer\nf1\nn{remote}:{port}->{local}:{client}\n");
            let b = format!("p{pid}\nc{name}\nf2\nn{local}:{client}->{remote}:{port}\n");
            match rng.below(12) {
                0 => listing.push_str(&a),
                1 => listing.push_str(&b),
                2 => listing.push_str(&format!("{a}{b}{b}")),
                3 => listing.push_str(&format!("{a}{b}p80\nn{local}:{client}->{remote}:{port}\n")),
                4 => listing.push_str(&format!("{}\n", soup(&mut rng, 4))),
                5 => listing.push_str(&format!("{b}{a}")),
                _ => listing.push_str(&format!("{a}{b}")),
            }
        }
        let servers = *rng.choice(&[&[982, 983][..], &[982, 983], &[982], &[]]);
        parse_case(&mut cases, &listing, servers, port);
    }
    cases.compare();
}

pub mod metadata {
    // telemetry.py: def _bounded_command(arguments, *, limit, timeout, ok_codes, merge_stderr)
    pub(super) fn run(args: &[String]) -> Result<String, super::CallerError> {
        bounded_command(args, 0.5, 8192, &[0, 1])
            .map_err(|CallerError(code, detail)| super::CallerError(code, detail))
    }

    include!("../src/local_callers.rs");
}

// telemetry.py: def _bounded_command(arguments, *, limit, timeout, ok_codes, merge_stderr)
fn metadata_spawn_case(command: &str, expected_code: &str) {
    python_version::require_python();
    let result = metadata::run(&[command.into()]);
    let code = result.as_ref().expect_err("command must fail to start").0;
    let mut cases = Cases::default();
    cases.add(
        "bounded_command",
        vec![Value::string(command)],
        outcome(result, Value::string),
    );
    cases.compare();
    assert_eq!(code, expected_code, "{command}");
}

#[test]
fn metadata_failure_stops_background_writer() {
    use std::fs;
    let dir = agiw_orchestrator_mcp::urandom::mkdtemp("metadata-exit-").unwrap();
    let marker = dir.join("done");
    let result = metadata::run(&[
        "/bin/sh".into(),
        "-c".into(),
        "exec >/dev/null 2>&1; (/bin/sleep .3; touch \"$0\") & exit 7".into(),
        marker.to_str().unwrap().into(),
    ]);
    std::thread::sleep(std::time::Duration::from_millis(600));
    let survived = marker.exists();
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(result.unwrap_err().0, "OSERROR");
    assert!(!survived);
}

#[test]
fn metadata_spawn_missing_command_matches_python() {
    metadata_spawn_case(
        concat!(env!("CARGO_MANIFEST_DIR"), r"/missing 'caller'\command"),
        "FILENOTFOUNDERROR",
    );
}

#[test]
fn metadata_spawn_non_executable_matches_python() {
    metadata_spawn_case(
        concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"),
        "PERMISSIONERROR",
    );
}

#[test]
fn metadata_spawn_not_a_directory_matches_python() {
    metadata_spawn_case(
        concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml/sub"),
        "NOTADIRECTORYERROR",
    );
}

// local_callers.py: def _pids(self, state: str, port: int, deadline: float) -> str
fn pids_case(cases: &mut Cases, state: &str, text: &str, code: i32, err: &str, deadline: f64) {
    let mut feed = LocalCallers::new(
        Some(Box::new(|_, _| {
            Ok(CommandOutput {
                returncode: code,
                stdout: text.to_string(),
                stderr: err.to_string(),
            })
        })),
        Some(Box::new(|| 0.0)),
        None,
    );
    let answer = outcome(feed.pids(state, 4321, deadline), Value::string);
    cases.add(
        "pids",
        vec![
            Value::string(state),
            Value::integer(4321),
            Value::Float(deadline),
            Value::Array(vec![
                Value::integer(code.into()),
                Value::string(text),
                Value::string(err),
            ]),
        ],
        answer,
    );
}

#[test]
fn incomplete_socket_is_not_an_empty_listing() {
    assert!(validate_output("p10\ncStudio\nf4\n", "ESTABLISHED", 5200).is_err());
}

#[test]
// local_callers.py: def _pids(self, state: str, port: int, deadline: float) -> str
fn process_envelopes_and_diagnostics_match_python() {
    python_version::require_python();
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    for text in [
        "",
        " \r ",
        "f1\n",
        "p4",
        "p4\n",
        "p4\ncX\n",
        "p4\ncX\nf4\n",
        "p4\ncX\nf4\nf5\nn*:4321\n",
        "p4\ncX\nf4\np5\ncY\nn*:4321\n",
        "cX\n",
        "p7\np8\ncY\n",
        "p3\nc\n",
        "p7\ncX\ncY\n",
        "p1\nn*:4321\n",
        "p1\ncX\nn\n",
        "nfoo\n",
        "p2\ncX\nn*:4321\n",
        "p2\ncX\nn*:22\n",
        "p2\ncX\nn127.0.0.1:1\n",
        "p2\ncX\nn1:2->3:4\n",
        "p2\ncX\nn[::]:4321\n",
        "p2\ncX\nlsof: warning\n",
        "p2147483647\ncX\n",
        "p2147483648\ncX\n",
        "p00000000001\ncX\n",
        "p0000000001\ncX\n",
        "p+1\ncX\n",
        "p０\ncX\n",
        "p0\ncX\n",
        "p1\u{2028}cX\n",
        "p1\ncX\u{85}bad\n",
        "p1\ncX\r\nn*:4321\r\n",
        "p1\ncX\nn1\np2\n",
        "p1\ncX\nn1\np2\np3\n",
        "p1\nc \n",
        "  p1\n",
    ] {
        for state in ["LISTEN", "ESTABLISHED"] {
            pids_case(&mut cases, state, text, 0, "", 0.5);
        }
    }
    for (text, code, err, deadline) in [
        ("", 0, "", -1.0),
        ("", 0, "", 0.0),
        ("", 1, "", 0.5),
        (" \n", 1, " \t", 0.5),
        ("p2\ncX\n", 1, "", 0.5),
        ("", 2, "", 0.5),
        ("", 0, "error", 0.5),
        ("", -9, "", 0.5),
    ] {
        pids_case(&mut cases, "LISTEN", text, code, err, deadline);
    }
    for size in [(1 << 20) - 2, (1 << 20) - 1] {
        let text = format!("f{}\n", "é".repeat(size));
        pids_case(&mut cases, "LISTEN", &text, 0, "", 0.5);
    }
    for _ in 0..count {
        let mut listing = String::new();
        for _ in 0..=rng.below(7) {
            let junk = soup(&mut rng, 4);
            let field = *rng.choice(&[
                "p3",
                "p982",
                "cAgent",
                "f42",
                "n*:4321",
                "n[::1]:4321",
                "c",
                "n",
                "p",
                &junk,
            ]);
            listing.push_str(field);
            listing.push_str(rng.choice(&["\n", "\n", "\n", "\r", "\r\n", "\u{2028}", ""]));
        }
        let state = rng.choice(&["LISTEN", "ESTABLISHED"]);
        let code = *rng.choice(&[0, 0, 0, 0, 1, 2]);
        let err = rng.choice(&["", "", "", "\u{a0}", "lsof: warning"]);
        pids_case(&mut cases, state, &listing, code, err, 0.5);
    }
    cases.compare();
}

const PATH: &str = "/Applications/Model Server";
const LISTEN: &str = "p982\ncServer\nn127.0.0.1:4321\n";

#[derive(Clone)]
struct Tick {
    now: f64,
    models: Vec<Value>,
    port: Value,
    owner: Value,
    known: Value,
    listen: Option<String>,
    established: Option<String>,
    paths: [Option<&'static str>; 2],
    cost: f64,
}

// local_callers.py: def sample(self, models: list[dict[str, Any]], *, port: int | None = None, listener: tuple[int, str] | None = None, activity_known: bool = False) -> tuple[list[dict[str, Any]] | None, dict[str, Any]]
fn fixture(text: &str) -> Value {
    match json::loads(text, json::LOADS) {
        Parsed::Value(value) => value,
        _ => panic!("fixture {text:?}"),
    }
}

impl Tick {
    // local_callers.py: def sample(self, models: list[dict[str, Any]], *, port: int | None = None, listener: tuple[int, str] | None = None, activity_known: bool = False) -> tuple[list[dict[str, Any]] | None, dict[str, Any]]
    fn busy(now: f64) -> Self {
        Self {
            now,
            models: vec![fixture(r#"{"host":"mac","state":"busy"}"#)],
            port: Value::integer(4321),
            owner: Value::Array(vec![Value::integer(982), Value::string(PATH)]),
            known: Value::Bool(false),
            listen: Some(LISTEN.to_string()),
            established: Some(connection("9", "client", 55555)),
            paths: [Some(PATH); 2],
            cost: 0.0,
        }
    }

    // local_callers.py: def sample(self, models: list[dict[str, Any]], *, port: int | None = None, listener: tuple[int, str] | None = None, activity_known: bool = False) -> tuple[list[dict[str, Any]] | None, dict[str, Any]]
    fn args(&self) -> Value {
        let result = |output: &Option<String>| {
            output.as_ref().map_or(Value::Null, |s| {
                Value::Array(vec![
                    Value::integer(i128::from(s.is_empty())),
                    Value::string(s),
                    Value::string(""),
                ])
            })
        };
        Value::Array(vec![
            Value::Float(self.now),
            Value::Array(self.models.clone()),
            self.port.clone(),
            self.owner.clone(),
            self.known.clone(),
            result(&self.listen),
            result(&self.established),
            Value::Array(
                self.paths
                    .map(|p| p.map_or(Value::Null, Value::string))
                    .to_vec(),
            ),
            Value::Float(self.cost),
        ])
    }
}

// local_callers.py: def sample(self, models: list[dict[str, Any]], *, port: int | None = None, listener: tuple[int, str] | None = None, activity_known: bool = False) -> tuple[list[dict[str, Any]] | None, dict[str, Any]]
fn sample_case(cases: &mut Cases, ticks: &[Tick]) {
    let index = Cell::new(0usize);
    let now = Cell::new(0.0);
    let calls = RefCell::new(Vec::new());
    let path_index = Cell::new(0usize);
    let mut feed = LocalCallers::new(
        Some(Box::new(|args, timeout| {
            let tick = &ticks[index.get()];
            calls.borrow_mut().push(Value::Array(vec![
                Value::Array(args.iter().cloned().map(Value::string).collect()),
                Value::Float(timeout),
            ]));
            now.set(now.get() + tick.cost);
            let output = if args.iter().any(|arg| arg == "-sTCP:LISTEN") {
                &tick.listen
            } else {
                &tick.established
            };
            let stdout = output
                .clone()
                .ok_or_else(|| CallerError("PERMISSIONERROR", "denied".into()))?;
            Ok(CommandOutput {
                returncode: i32::from(stdout.is_empty()),
                stdout,
                stderr: String::new(),
            })
        })),
        Some(Box::new(|| now.get())),
        Some(Box::new(|pid| {
            calls.borrow_mut().push(Value::integer(pid.into()));
            let path = ticks[index.get()].paths[path_index.get()];
            path_index.set(path_index.get() + 1);
            path.map(Into::into)
        })),
    );
    let mut answers = Vec::new();
    for (i, tick) in ticks.iter().enumerate() {
        index.set(i);
        now.set(tick.now);
        path_index.set(0);
        let owner = match &tick.owner {
            Value::Array(items) => Some(items.as_slice()),
            _ => None,
        };
        let (callers, source) = feed.sample(&tick.models, &tick.port, owner, &tick.known);
        answers.push(Value::Array(vec![
            Value::Array(vec![callers.map_or(Value::Null, Value::Array), source]),
            Value::Array(calls.take()),
        ]));
    }
    cases.add(
        "sample",
        ticks.iter().map(Tick::args).collect(),
        Value::Array(answers),
    );
}

#[test]
// local_callers.py: def sample(self, models: list[dict[str, Any]], *, port: int | None = None, listener: tuple[int, str] | None = None, activity_known: bool = False) -> tuple[list[dict[str, Any]] | None, dict[str, Any]]
fn sampling_identity_budget_and_cache_match_python() {
    python_version::require_python();
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    sample_case(
        &mut cases,
        &[Tick {
            owner: fixture(r#"[982,"/x\udcff"]"#),
            known: Value::Bool(true),
            models: vec![],
            ..Tick::busy(100.0)
        }],
    );
    let busy = Tick::busy(100.0);
    let next = Tick::busy(101.0);
    let failed = Tick {
        listen: None,
        ..Tick::busy(102.0)
    };
    sample_case(
        &mut cases,
        &[
            busy.clone(),
            Tick::busy(99.0),
            Tick::busy(101.999),
            failed,
            Tick::busy(103.0),
            Tick::busy(104.0),
        ],
    );
    for port in [
        "null",
        "true",
        "4321.0",
        r#""4321""#,
        "0",
        "65536",
        "1",
        "65535",
    ] {
        let tick = Tick {
            port: fixture(port),
            ..next.clone()
        };
        sample_case(&mut cases, &[busy.clone(), tick, next.clone()]);
    }
    for owner in [
        "null",
        "[]",
        "[982]",
        r#"[true,"x"]"#,
        r#"[0,"x"]"#,
        r#"[-1,"/Applications/Model Server"]"#,
        r#"[2147483648,"/Applications/Model Server"]"#,
        r#"[982.0,"/Applications/Model Server"]"#,
        r#"[982,""]"#,
        r#"[982,null]"#,
        r#"[982,"changed"]"#,
        r#"[983,"/Applications/Model Server"]"#,
        r#"[982,"x","y"]"#,
    ] {
        let tick = Tick {
            owner: fixture(owner),
            ..next.clone()
        };
        sample_case(&mut cases, &[busy.clone(), tick, next.clone()]);
    }
    for cost in [0.0, 0.3, 0.499, 0.5, 2.0] {
        sample_case(
            &mut cases,
            &[
                Tick {
                    cost,
                    ..busy.clone()
                },
                next.clone(),
            ],
        );
    }
    for paths in [
        [None, None],
        [Some("other"), None],
        [Some(PATH), None],
        [Some(PATH), Some("other")],
    ] {
        sample_case(
            &mut cases,
            &[
                Tick {
                    paths,
                    ..busy.clone()
                },
                next.clone(),
            ],
        );
    }
    for listen in [
        "",
        "p982\ncServer\n",
        "p983\ncOther\nn*:4321\n",
        "p982\ncS\nn*:4321\np3\ncB\nn[::1]:4321\n",
        "p982\ncS\nn*:4321\n",
        "p982\ncS\nn0.0.0.0:4321\n",
        "p982\ncS\nn[::]:4321\n",
        "p982\ncS\nn[0:0:0:0:0:0:0:0]:4321\n",
        "p982\ncS\nn[::1]:4321\n",
        LISTEN,
    ] {
        for established in [
            Some(""),
            Some("p7\ncA\nn192.0.2.1:55555->192.0.2.2:4321\n"),
            Some("p7\ncA\nn127.0.0.1:55555->127.0.0.1:4321\n"),
            Some("p1\n"),
            None,
        ] {
            sample_case(
                &mut cases,
                &[Tick {
                    listen: Some(listen.into()),
                    established: established.map(str::to_string),
                    ..busy.clone()
                }],
            );
        }
    }
    for model in [
        r#"{"host":"pc","state":"busy"}"#,
        r#"{"host":"mac","loaded":false}"#,
        r#"{"host":"mac","loaded":null}"#,
        r#"{"host":"mac","queued":true}"#,
        r#"{"host":"mac","queued":1}"#,
        r#"{"host":"mac","state":"generating"}"#,
    ] {
        for known in ["true", "false", "null", "1", r#""true""#] {
            let tick = Tick {
                models: vec![fixture(model)],
                known: fixture(known),
                ..next.clone()
            };
            sample_case(&mut cases, &[busy.clone(), tick, next.clone()]);
        }
    }
    for _ in 0..count {
        let mut ticks = Vec::new();
        let mut now = 100.0;
        for _ in 0..=rng.below(8) {
            now += rng.choice(&[-0.5, 0.0, 0.1, 1.9, 2.0, 3.0]);
            let mut tick = Tick::busy(now);
            tick.cost = *rng.choice(&[0.0, 0.01, 0.3, 0.499, 0.5]);
            tick.known = fixture(rng.choice(&["true", "1", "null", "false"]));
            if rng.below(3) == 0 {
                tick.models.clear();
                for _ in 0..rng.below(4) {
                    tick.models.push(Value::object(vec![
                        ("host", Value::string(rng.choice(&["pc", "mac", "mac"]))),
                        (
                            "state",
                            Value::string(rng.choice(&["busy", "generating", "idle", "unknown"])),
                        ),
                        (
                            "queued",
                            fixture(rng.choice(&["true", "-5", "0", "1", "2.0", "null"])),
                        ),
                        (
                            "loaded",
                            fixture(rng.choice(&["true", "false", "0", "null"])),
                        ),
                    ]));
                }
            }
            match rng.below(15) {
                0 => tick.owner = Value::Null,
                1 => tick.port = Value::integer(4322),
                2 => tick.listen = None,
                3 => tick.listen = Some(soup(&mut rng, 5)),
                4 => tick.paths[0] = None,
                5 => tick.paths[1] = Some("replaced"),
                6 => tick.established = None,
                7 => tick.established = Some(String::new()),
                8 => tick.established = Some(soup(&mut rng, 8)),
                9 => tick.established = Some(connection("57", &soup(&mut rng, 4), 45678)),
                _ => {}
            }
            ticks.push(tick);
        }
        sample_case(&mut cases, &ticks);
    }
    cases.compare();
}
