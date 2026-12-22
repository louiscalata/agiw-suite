mod fuzz_support;
mod leaf_oracle;
mod python_version;

use agiw_orchestrator_mcp::client_models::{self as m, Observation};
use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use agiw_orchestrator_mcp::urandom::mkdtemp;
use fuzz_support::{soup, XorShift64Star};
use std::fs;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

const ORACLE: &str = r#"
import contextlib, datetime as dt, io, json, os, sqlite3, stat, sys, time
from pathlib import Path
from types import SimpleNamespace
sys.path.insert(0,sys.argv[1])
import client_models as m

def fixture(raw):
    info = SimpleNamespace(st_mode=stat.S_IFREG|0o600, st_size=len(raw), st_uid=os.getuid(),
                           st_dev=1, st_ino=2, st_nlink=1, st_mtime_ns=0)
    stream = io.BytesIO(raw)
    m.os = SimpleNamespace(**vars(os))
    m.os.open = lambda *a: 17
    m.os.close = lambda fd: None
    m.os.read = lambda fd,n: stream.read(n)
    m.os.fstat = lambda fd: info
    m.os.lseek = lambda fd,n,whence: stream.seek(n,whence)
    return SimpleNamespace(lstat=lambda: info)

def database(sessions, messages, setup=""):
    db = sqlite3.connect(":memory:")
    db.executescript("CREATE TABLE session(id TEXT, model TEXT, time_updated);"
                     "CREATE TABLE message(session_id TEXT, data TEXT, time_created);")
    db.executemany("INSERT INTO session VALUES (?,?,?)", sessions)
    db.executemany("INSERT INTO message VALUES (?,?,?)", messages)
    if setup:
        db.executescript(setup)
    path = SimpleNamespace(parent=Path("/fixture"),lstat=fixture(b"").lstat,as_uri=lambda: "file:///fixture/db")
    m.sqlite3 = SimpleNamespace(connect=lambda *a,**kw:db,Error=sqlite3.Error)
    m._safe = lambda *a,**kw:True
    return m._opencode_observations(path,float("inf"))

def run(kind,a):
    if kind=="scalar":
        return [m._model(a[0]),m._timestamp(a[0])]
    if kind=="hook":
        return m.normalize_claude_subagent_hook(a[0],dt.datetime.fromisoformat(a[1]))
    if kind=="read_feed":
        try:
            return m._read_subagent_feed(fixture(bytes.fromhex(a[0])))
        except (OSError, ValueError, TypeError, RecursionError) as exc:
            return {"raised":type(exc).__name__.upper()}
    if kind=="feed":
        return m.collect_claude_subagents(a[0],feed_path=fixture(bytes.fromhex(a[1])),
                                          owner_session_id="owner",source_complete=True)
    if kind=="missing":
        return m.collect_claude_subagents(a[0],feed_path=Path(a[1]) if a[1] else None,
                                          owner_session_id=a[2],source_complete=a[3])
    if kind=="tail":
        raw = bytes.fromhex(a[0])
        path = fixture(b"x"+raw if a[1] else raw)
        m._safe = lambda *a,**kw:True
        records = m._tail_records(path,None,len(raw))
        m._recent_files = lambda *a,**kw:[path]
        m._CODEX_DEEP = {}
        calls = []
        def read(path,root,limit=m._MAX_TAIL):
            if limit == m._MAX_CODEX_DEEP_TAIL:
                calls.append(limit)
                return a[2]
            return records
        m._tail_records = read
        return [records,m._codex_turn_contexts(records),m._file_observations(None,"claude",float("inf")),
                m._file_observations(None,"codex",float("inf")),bool(calls)]
    if kind=="recent":
        root = Path("/fixture")
        def entry(path,mtime):
            return SimpleNamespace(path=path,name=Path(path).name,
                                   stat=lambda **kw:SimpleNamespace(st_mtime=mtime))
        dirs = [entry(root/"project",0)]
        files = [entry(name,t) for t,name in a]
        m.os = SimpleNamespace(**vars(os))
        m.os.scandir = lambda path:contextlib.nullcontext(dirs if path==root else files)
        m._safe = lambda *a,**kw:True
        return list(map(str,m._recent_files(root,codex=False,deadline=float("inf"))))
    if kind=="opencode":
        return database(*a)
    if kind=="source_sql":
        return database([],[],a[0])
    if kind=="source_tail":
        path = fixture(bytes.fromhex(a[0]))
        m._safe = lambda *a,**kw:True
        return m._tail_records(path,None)
    if kind=="session_sql":
        try: return database([],[],a[0])
        except TypeError: return {"raised":"TYPEERROR"}
    if kind=="project":
        return m._project(*a)
    if kind=="cache":
        class Miss(Exception): pass
        def miss(): raise Miss
        m._roots = miss
        m._cache = (time.monotonic(),a[0])
        try: return m.collect_clients(a[1])
        except Miss: return None
    if kind=="clients":
        return m.collect_clients(a[0],roots={k:Path(v) for k,v in a[1].items()})
    if kind=="roots":
        return {k:str(p) for k,p in m._roots().items()}
    if kind=="safe":
        return m._safe(Path(a[0]),Path(a[1]),directory=a[2])
    raise AssertionError(kind)

original = vars(m).copy()
for line in sys.stdin:
    kind,args=json.loads(line)
    vars(m).update(original)
    try:
        answer=run(kind,args)
    except KeyError as exc:
        answer={"raised":type(exc).__name__.upper()}
    except (OverflowError,ValueError,TypeError,RecursionError) as exc:
        answer={"raised":type(exc).__name__.upper(),"message":str(exc)}
    print(json.dumps(answer,sort_keys=True,separators=(",",":")))
"#;

#[derive(Default)]
struct Cases {
    input: String,
    answers: Vec<String>,
}

impl Cases {
    // client_models.py: def collect_clients(now: float | None = None, *, roots: dict[str, Path] | None = None, subagent_feed_path: Path | None = None, subagent_owner_session_id: str | None = None, subagent_source_complete: bool = False) -> tuple[list[dict], list[dict]]
    fn add(&mut self, kind: &str, args: Vec<Value>, answer: Value) {
        let case = Value::Array(vec![Value::string(kind), Value::Array(args)]);
        self.input
            .push_str(&json::dumps(&case, json::DUMPS_COMPACT));
        self.input.push('\n');
        self.answers
            .push(json::dumps(&answer, json::DUMPS_COMPACT_SORTED));
    }

    // client_models.py: def collect_clients(now: float | None = None, *, roots: dict[str, Path] | None = None, subagent_feed_path: Path | None = None, subagent_owner_session_id: str | None = None, subagent_source_complete: bool = False) -> tuple[list[dict], list[dict]]
    fn compare(self) {
        leaf_oracle::compare(ORACLE, &self.input, self.answers);
    }
}

// client_models.py: def collect_clients(now: float | None = None, *, roots: dict[str, Path] | None = None, subagent_feed_path: Path | None = None, subagent_owner_session_id: str | None = None, subagent_source_complete: bool = False) -> tuple[list[dict], list[dict]]
fn corpus() -> (XorShift64Star, usize) {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_A61F, |s| s.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(500, |s| s.parse().expect("cases"));
    (XorShift64Star::new(seed), count)
}

// client_models.py: def _tail_records(path: Path, root: Path, limit: int = _MAX_TAIL) -> list[dict[str, Any]]
fn parse(s: &str) -> Value {
    let Parsed::Value(v) = json::loads(s, json::LOADS) else {
        panic!("invalid fixture")
    };
    v
}

// client_models.py: def _tail_records(path: Path, root: Path, limit: int = _MAX_TAIL) -> list[dict[str, Any]]
fn hex(bytes: &[u8]) -> Value {
    Value::string(bytes.iter().map(|b| format!("{b:02x}")).collect::<String>())
}

// client_models.py: def _model(value: Any) -> str | None
fn candidate(rng: &mut XorShift64Star) -> Value {
    match rng.below(9) {
        0 => Value::Null,
        1 => Value::Bool(true),
        2 => Value::integer(123),
        3 => Value::string(soup(rng, 4)),
        4 => Value::string("x".repeat(159 + rng.below(3))),
        _ => Value::string(rng.choice(&[
            "a",
            "agent.2",
            "m/v+1:Q4_K",
            "q:1-2",
            "_bad",
            "a b",
            "4",
            "x\n",
        ])),
    }
}

// client_models.py: def _timestamp(value: Any) -> float | None
fn clock(rng: &mut XorShift64Star) -> Value {
    match rng.below(7) {
        0 => candidate(rng),
        1 => Value::integer(1_700_000_000_000 + rng.below(100000) as i128),
        2 => Value::Float(1_700_000_000.0 + rng.below(1000000) as f64 / 1e6),
        3 => Value::Float(f64::from_bits(rng.next_u64())),
        4 => Value::string("2024-02-29T12:35:56.123456Z"),
        _ => Value::string(format!(
            "{:04}-{:02}-{:02}{}{:02}:{:02}:{:02}.{:07}{}",
            1999 + rng.below(103),
            rng.below(14),
            rng.below(33),
            rng.choice(&["T", " ", "🕙"]),
            rng.below(25),
            rng.below(61),
            rng.below(62),
            rng.below(10_000_000),
            rng.choice(&["Z", "+01", "-03:30", "+0545", "+25:00", "+06:01:10.4"])
        )),
    }
}

// client_models.py: def _timestamp(value: Any) -> float | None
fn scalar(cases: &mut Cases, v: Value) {
    let answer = Value::Array(vec![
        m::model(&v).map_or(Value::Null, Value::string),
        m::timestamp(&v).map_or(Value::Null, Value::Float),
    ]);
    cases.add("scalar", vec![v], answer);
}

#[test]
// client_models.py: def _timestamp(value: Any) -> float | None
fn compact_week_separators_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    for at in [
        "2024W01212:00Z",
        "2024W01200Z",
        "2024W011012Z",
        "2024W012000Z",
        "2024W012T12:00Z",
        "2024W018012Z",
        "2024W0121Z",
    ] {
        scalar(&mut cases, Value::string(at));
    }
    cases.compare();
}

#[test]
// client_models.py: def _timestamp(value: Any) -> float | None
fn compact_fractional_clocks_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    for at in [
        "2024-01-01T201200123456Z",
        "20240101T20120099",
        "2024W012T201200123456789+01",
        "2024W0120201200123456Z",
        "2024-01-01T20:12:00+00000099",
        "2024-01-01T201Z",
        "2024-01-01T20123+01",
        "2024-01-01T2012001Z",
        "2024-01-01T2012001",
        "2024-01-01T20:12:00+0000001",
        "2024-01-01T2012001xZ",
    ] {
        scalar(&mut cases, Value::string(at));
    }
    cases.compare();
}

#[test]
// client_models.py: def _timestamp(value: Any) -> float | None
fn models_and_timestamps_match_python() {
    python_version::require_python();
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    let mut values = vec![
        Value::Null,
        Value::Bool(true),
        Value::Array(vec![]),
        Value::Object(vec![]),
        Value::Float(f64::NAN),
        Value::Float(f64::INFINITY),
        Value::Integer("9".repeat(4300)),
        Value::string("a".repeat(160)),
        Value::string("z".repeat(161)),
    ];
    for bound in [
        946684800,
        4102444800,
        100000000000,
        946684800000,
        4102444800000,
    ] {
        for d in -1..=1 {
            values.push(Value::integer(bound + d));
        }
    }
    for s in [
        "",
        "x\n",
        "3_a:b.c/d+e-z",
        "X!",
        "2024-02-29",
        "2000-01-01T00:00:00Z",
        "1999-12-31T23:59:59.999999Z",
        "2100-01-01T01:00:00+01:00",
        "2100-02-29",
        "2026-03-08T02:30:00",
        "2026-11-01T01:30:00",
        "20251231T235959,123456789+0530",
        "2024-02-29T05.5Z",
        "2024-02-29T12:30:00+00:00:00.5",
        "2020-W53-7T00:00:00Z",
        "2024W012T2205Z",
        "2023-W53-1",
        "2024-W01",
        "2025-02-30T00:00:00Z",
        "2020-01-01T12:34:60Z",
        "0000-01-01",
        "2020-00-00",
        "2024-01-01T12+00:99",
        "2024-01-01T00:01:00+00:00:60",
        "20200101🙂123000Z",
        "2024-10-10T2🕙:20Z",
        "2024-01-01T24:00Z",
    ] {
        values.push(Value::string(s));
    }
    for _ in 0..count {
        values.push(candidate(&mut rng));
        values.push(clock(&mut rng));
    }
    for v in values {
        scalar(&mut cases, v);
    }
    cases.compare();
}

// client_models.py: def normalize_claude_subagent_hook(payload: dict[str, Any], observed_at: dt.datetime) -> dict[str, Any]
fn hook(cases: &mut Cases, payload: Value, at: &str) {
    let answer =
        m::normalize_claude_subagent_hook(&payload, at).unwrap_or_else(|(kind, message)| {
            Value::object(vec![
                ("raised", Value::string(kind)),
                ("message", Value::string(message)),
            ])
        });
    cases.add("hook", vec![payload, Value::string(at)], answer);
}

#[test]
// client_models.py: def normalize_claude_subagent_hook(payload: dict[str, Any], observed_at: dt.datetime) -> dict[str, Any]
fn hook_z_separator_matches_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    let payload =
        parse(r#"{"hook_event_name":"SubagentStart","session_id":"owner","agent_id":"a"}"#);
    for at in [
        "2024-01-01Z00:00:00Z",
        "2024-01-01Z00:00:00+02",
        "20240101Z123456789012Z",
        "20240101Z1200",
    ] {
        hook(&mut cases, payload.clone(), at);
        scalar(&mut cases, Value::string(at));
    }
    cases.compare();
}

#[test]
// client_models.py: def normalize_claude_subagent_hook(payload: dict[str, Any], observed_at: dt.datetime) -> dict[str, Any]
fn normalization_matches_python() {
    python_version::require_python();
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    let valid = parse(
        r#"{"hook_event_name":"SubagentStart","session_id":"owner","agent_id":"a","prompt":"ignored"}"#,
    );
    for at in [
        "2024-01-01T00:00:00.000001+02:30",
        "2024-01-01",
        "2024-01-01T00:00:00Z",
        "0001-01-01T00:00+01:00",
        "9999-12-31T23:59-02:00",
    ] {
        hook(&mut cases, valid.clone(), at);
    }
    for _ in 0..count {
        let mut payload = valid.clone();
        match rng.below(7) {
            0 => payload.set(
                "hook_event_name",
                rng.choice(&[
                    Value::Array(vec![]),
                    Value::Object(vec![]),
                    Value::Null,
                    Value::string("Stop"),
                ])
                .clone(),
            ),
            1 => payload.set("agent_id", candidate(&mut rng)),
            2 => payload.set("session_id", candidate(&mut rng)),
            3 => payload.set("agent_type", Value::string("🚀".repeat(79 + rng.below(3)))),
            4 => payload.set("agent_type", candidate(&mut rng)),
            _ => payload.set("hook_event_name", Value::string("SubagentStop")),
        }
        let at = format!(
            "2026-12-15T01:02:03.{:06}{}",
            rng.below(1_000_000),
            rng.choice(&["Z", "-03:30", "+05:45", "", "+13:00"])
        );
        hook(&mut cases, payload, &at);
    }
    cases.compare();
}

// client_models.py: def collect_claude_subagents(now: float, *, feed_path: Path | None = None, owner_session_id: str | None = None, source_complete: bool = False) -> dict[str, Any]
fn event(what: &str, owner: &str, id: &str, second: usize) -> Value {
    Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("client", Value::string("claude-code")),
        ("event", Value::string(what)),
        ("ownerSessionId", Value::string(owner)),
        ("agentId", Value::string(id)),
        (
            "observedAt",
            Value::string(format!("2024-01-01T00:00:{second:02}Z")),
        ),
        ("agentType", Value::string("review")),
    ])
}

// client_models.py: def _read_subagent_feed(path: Path) -> list[dict[str, Any]]
fn feed(cases: &mut Cases, raw: &[u8], now: f64) {
    let answer = match m::parse_subagent_feed(raw) {
        Ok(records) => m::summarize_subagents(now, "owner", &records),
        Err(_) => m::subagent_unknown("unavailable-or-invalid-feed", None, false, Some("owner")),
    };
    cases.add("feed", vec![Value::Float(now), hex(raw)], answer);
}

// client_models.py: def _read_subagent_feed(path: Path) -> list[dict[str, Any]]
fn read_feed(cases: &mut Cases, raw: &[u8]) {
    let answer = m::parse_subagent_feed(raw)
        .map(Value::Array)
        .unwrap_or_else(|code| Value::object(vec![("raised", Value::string(code))]));
    cases.add("read_feed", vec![hex(raw)], answer);
}

#[test]
// client_models.py: def unique_pairs(pairs: list[tuple[str, Any]]) -> dict[str, Any]
fn nonfinite_feed_errors_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    for constant in ["NaN", "Infinity", "-Infinity"] {
        for line in [
            format!(r#"{{"x":{constant}}}"#),
            format!(r#"{{"x":{constant},"#),
            format!("[{constant}"),
            format!("[{constant}]"),
            format!(r#"{{"x":{constant},"x":1}}"#),
            format!(r#"{{"x":{constant},"x":1,"#),
            format!(r#"{{"x":{{"n":{constant},"n":0}},"#),
        ] {
            read_feed(&mut cases, line.as_bytes());
        }
    }
    cases.compare();
}

#[test]
// client_models.py: def _read_subagent_feed(path: Path) -> list[dict[str, Any]]
fn feed_refusals_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    for raw in [
        b"{}".as_slice(),
        b"{",
        b"\xff",
        b"\xff\xfe{\0}\0",
        b"[]",
        b"{\"x\":1,\"x\":2}",
        b"{\"x\":{\"n\":null,\"n\":0}}",
        b"{\"x\":NaN}",
        b"{}\r\n{}\n",
        format!("{{\"n\":{}}}", "1".repeat(4301)).as_bytes(),
        &b"{}\n".repeat(257),
        &b" ".repeat(131073),
    ] {
        read_feed(&mut cases, raw);
    }
    cases.compare();
}

#[test]
// client_models.py: def collect_claude_subagents(now: float, *, feed_path: Path | None = None, owner_session_id: str | None = None, source_complete: bool = False) -> dict[str, Any]
fn lifecycle_and_feed_bounds_match_python() {
    python_version::require_python();
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    let epoch = 1704067200.0;
    let start = json::dumps(&event("start", "owner", "agent", 0), json::DUMPS_COMPACT);
    let end = json::dumps(&event("terminal", "owner", "agent", 1), json::DUMPS_COMPACT);
    feed(
        &mut cases,
        format!("{start}\n{end}")
            .replace("T00", r"\ud80000")
            .as_bytes(),
        epoch + 1.0,
    );
    feed(
        &mut cases,
        format!("{start}\n{end}")
            .replace("review", r"x\ud800")
            .as_bytes(),
        epoch + 1.0,
    );
    for age in [
        -0.001, -0.0004, 0.0, 1.2345, 29.9999, 30.0, 30.0004, 30.0006,
    ] {
        feed(&mut cases, start.as_bytes(), epoch + age);
        feed(
            &mut cases,
            format!("{end}\r\n{start}\n").as_bytes(),
            epoch + 1.0 + age,
        );
    }
    for raw in [
        "",
        "\n",
        "[]",
        "null",
        r#"{"a":{"k":1,"k":2}}"#,
        "{}",
        "{bad}",
        &format!("{start}\r{start}"),
        &end,
        &format!("{start}\n\n"),
        &start.replace(
            r#""schemaVersion":1"#,
            r#""schemaVersion":1,"schemaVersion":1"#,
        ),
        &start.replace(r#""schemaVersion":1"#, r#""schemaVersion":true"#),
        &start.replace('Z', ""),
        &"{}\n".repeat(256),
        &"{}\n".repeat(257),
        &format!("{start}{}", " ".repeat(131072 - start.len())),
        &format!("{start}{}", " ".repeat(131073 - start.len())),
    ] {
        feed(&mut cases, raw.as_bytes(), epoch + 1.0);
    }
    feed(&mut cases, b"\xff", epoch);
    for _ in 0..count {
        let mut raw = String::new();
        for _ in 0..rng.below(10) {
            let mut row = event(
                rng.choice(&["start", "terminal"]),
                rng.choice(&["owner", "owner", "other"]),
                rng.choice(&["a", "b", "c"]),
                rng.below(5),
            );
            if rng.below(7) == 0 {
                row.set(
                    rng.choice(&[
                        "schemaVersion",
                        "event",
                        "observedAt",
                        "client",
                        "agentType",
                        "agentId",
                        "ownerSessionId",
                        "extra",
                    ]),
                    candidate(&mut rng),
                );
            }
            raw.push_str(&json::dumps(&row, json::DUMPS_COMPACT));
            raw.push_str(rng.choice(&["\r", "\n", "\r\n"]));
        }
        feed(
            &mut cases,
            raw.as_bytes(),
            epoch + *rng.choice(&[3.25, 6.0, 30.0, 35.0]),
        );
    }
    for path in [None, Some("src/client_models.rs/missing")] {
        for owner in [None, Some("bad/owner"), Some("owner")] {
            for complete in [false, true] {
                cases.add(
                    "missing",
                    vec![
                        Value::Float(epoch),
                        path.map_or(Value::Null, Value::string),
                        owner.map_or(Value::Null, Value::string),
                        Value::Bool(complete),
                    ],
                    m::collect_claude_subagents(epoch, path.map(Path::new), owner, complete),
                );
            }
        }
    }
    cases.compare();
}

// client_models.py: def _project(client: str, observations: list[tuple], now: float) -> tuple[dict, dict]
fn observations(items: &[Observation]) -> Value {
    Value::Array(
        items
            .iter()
            .map(|item| {
                let mut tuple = vec![
                    Value::string(&item.model),
                    Value::Float(item.when),
                    Value::string(&item.source),
                ];
                if let Some(state) = &item.state {
                    tuple.push(Value::string(state));
                }
                Value::Array(tuple)
            })
            .collect(),
    )
}

// client_models.py: def _tail_records(path: Path, root: Path, limit: int = _MAX_TAIL) -> list[dict[str, Any]]
fn tail(cases: &mut Cases, raw: &[u8], truncated: bool) {
    let records = m::parse_tail(raw, truncated).unwrap();
    let codex = m::codex_turn_contexts(&records);
    let claude =
        m::session_observations(&records, "claude", || panic!("unexpected deep scan")).unwrap();
    let deep = [
        parse(r#"{"type":"turn_context","timestamp":1700000002,"payload":{"model":"first"}}"#),
        parse(r#"{"type":"turn_context","timestamp":1700000001,"payload":{"model":"last"}}"#),
        parse(r#"{"type":"turn_context","payload":{"model":"missing-time"}}"#),
    ];
    let mut scanned = false;
    let session = m::session_observations(&records, "codex", || {
        scanned = true;
        Ok(m::codex_turn_contexts(&deep).pop())
    })
    .unwrap();
    cases.add(
        "tail",
        vec![hex(raw), Value::Bool(truncated), Value::Array(deep.into())],
        Value::Array(vec![
            Value::Array(records),
            observations(&codex),
            observations(&claude),
            observations(&session),
            Value::Bool(scanned),
        ]),
    );
}

#[test]
// client_models.py: def _recent_files(root: Path, *, codex: bool, deadline: float) -> list[Path]
fn recent_files_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    let (mut rng, count) = corpus();
    for _ in 0..count {
        let mut candidates = Vec::new();
        let mut args = Vec::new();
        for i in 0..rng.below(15) {
            let t = rng.below(4) as f64;
            let path = format!("/fixture/project/session-{i}.jsonl");
            args.push(Value::Array(vec![Value::Float(t), Value::string(&path)]));
            candidates.push((t, PathBuf::from(path)));
        }
        let files = m::newest_files(candidates)
            .iter()
            .map(|p| Value::string(p.to_str().expect("fixture path")))
            .collect();
        cases.add("recent", args, Value::Array(files));
    }
    cases.compare();
}

#[test]
// client_models.py: def _file_observations(root: Path, client: str, deadline: float) -> list[tuple[str, float, str]]
fn bounded_tails_and_records_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    let (mut rng, count) = corpus();
    let row = r#"{"type":"turn_context","timestamp":1700000000,"payload":{"model":"a"}}"#;
    let padded = row.to_owned() + &" ".repeat(262144 - row.len());
    tail(
        &mut cases,
        format!("{padded}\n{padded} \n").as_bytes(),
        false,
    );
    tail(
        &mut cases,
        b"\xff\n[]\n{}\n{\"a\":1,\"a\":2}\r\n\xef\xbb\xbf{}\n",
        false,
    );
    tail(
        &mut cases,
        &row.encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
        false,
    );
    for _ in 0..count {
        let mut raw = String::new();
        for _ in 0..rng.below(9) {
            let (kind, key) = *rng.choice(&[
                ("assistant", "message"),
                ("turn_context", "payload"),
                ("assistant", "payload"),
                ("tool", "message"),
            ]);
            let inner = if rng.below(7) == 0 {
                Value::Null
            } else {
                Value::object(vec![("model", candidate(&mut rng))])
            };
            let record = Value::object(vec![
                ("type", Value::string(kind)),
                (key, inner),
                ("timestamp", clock(&mut rng)),
            ]);
            raw.push_str(&json::dumps(&record, json::DUMPS_COMPACT));
            raw.push_str(rng.choice(&["\n", "\r\n", "\nnull\n", "?\n"]));
        }
        tail(&mut cases, raw.as_bytes(), rng.below(2) == 0);
    }
    cases.compare();
}

#[test]
// client_models.py: def _opencode_observations(path: Path, deadline: float) -> list[tuple[str, float, str, str]]
fn messages_and_session_choices_match_python() {
    python_version::require_python();
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    for i in 0..count + 4 {
        let message = Value::object(vec![
            (
                "role",
                Value::string(rng.choice(&["assistant", "user", "assistant"])),
            ),
            ("modelID", candidate(&mut rng)),
            ("time", Value::object(vec![("created", clock(&mut rng))])),
        ]);
        let (raw, choice, created) = if i < 4 {
            let body = r#"{"role":"assistant","modelID":"model"}"#;
            let setting = r#"{"id":"chosen"}"#;
            (
                Value::string(body.to_owned() + &" ".repeat(262143 + i - body.len())),
                Value::string(format!("{setting:width$}", width = 4095 + i)),
                Value::integer(1700000000),
            )
        } else {
            let raw = if rng.below(5) == 0 {
                candidate(&mut rng)
            } else {
                Value::string(json::dumps(&message, json::DUMPS_COMPACT))
            };
            let choice = Value::object(vec![("id", candidate(&mut rng))]);
            (
                raw,
                Value::string(json::dumps(&choice, json::DUMPS_COMPACT)),
                clock(&mut rng),
            )
        };
        let mut found = Vec::new();
        found.extend(m::observed_message(&raw, &created));
        found.extend(m::session_choice(&choice, &created));
        let sessions = Value::Array(vec![Value::Array(vec![
            Value::string("session"),
            choice,
            created.clone(),
        ])]);
        let messages = Value::Array(vec![Value::Array(vec![
            Value::string("older"),
            raw,
            created,
        ])]);
        cases.add("opencode", vec![sessions, messages], observations(&found));
    }
    cases.compare();
}

// client_models.py: def _opencode_observations(path: Path, deadline: float) -> list[tuple[str, float, str, str]]
fn query_opencode(setup: &str) -> std::io::Result<Vec<Observation>> {
    let sql = format!(
        "CREATE TABLE session(id TEXT,model TEXT,time_updated);
         CREATE TABLE message(session_id TEXT,data TEXT,time_created);
         {setup}\n{}",
        m::opencode_query()
    );
    let rows = leaf_oracle::run(
        Command::new("/usr/bin/sqlite3").args([
            "-init",
            "/dev/null",
            "-batch",
            "-safe",
            "-bail",
            ":memory:",
        ]),
        &sql,
    );
    m::parse_opencode_rows(&rows)
}

// client_models.py: def _opencode_observations(path: Path, deadline: float) -> list[tuple[str, float, str, str]]
fn session_order(cases: &mut Cases, times: &[&str]) {
    let mut setup = String::new();
    for (i, time) in times.iter().enumerate() {
        setup.push_str(&format!(
            r#"INSERT INTO session VALUES('s{i}',NULL,{time});
INSERT INTO message VALUES('s{i}','{{"role":"assistant","modelID":"m{i}"}}',1700000000);
"#
        ));
    }
    let answer = match query_opencode(&setup) {
        Ok(found) => observations(&found),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
            let message = e.to_string();
            let (kind, _) = message.split_once(':').expect("Python exception class");
            Value::object(vec![("raised", Value::string(kind.to_ascii_uppercase()))])
        }
        Err(e) => panic!("unexpected SQLite error: {e}"),
    };
    cases.add("session_sql", vec![Value::string(setup)], answer);
}

#[test]
// client_models.py: def _opencode_observations(path: Path, deadline: float) -> list[tuple[str, float, str, str]]
fn session_sort_empty_keys_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    session_order(&mut cases, &["''", "X''", "1", "0", "0.0", "NULL", "-1"]);
    for empty in ["''", "X''"] {
        session_order(&mut cases, &[empty, "1", "2", "3", "4", "5", "6", "7", "8"]);
    }
    cases.compare();
}

#[test]
// client_models.py: def _opencode_observations(path: Path, deadline: float) -> list[tuple[str, float, str, str]]
fn session_sort_mixed_keys_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    session_order(&mut cases, &["1", "'2024-01-01'"]);
    session_order(&mut cases, &["X'01'", "1.5"]);
    session_order(&mut cases, &["'z'", "X'01'"]);
    session_order(&mut cases, &["'z'", "'a'", "'z'"]);
    session_order(&mut cases, &["X'02'", "X'01'"]);
    let mut times = ["'a'"; 33];
    times[0] = "''";
    session_order(&mut cases, &times[..32]);
    session_order(&mut cases, &times);
    cases.compare();

    assert!(
        !include_str!("../src/client_models.rs").contains("pub struct SessionTimeTypeError"),
        "SessionTimeTypeError must stay private"
    );
}

#[test]
// client_models.py: def _opencode_observations(path: Path, deadline: float) -> list[tuple[str, float, str, str]]
fn bounded_sql_queries_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    let mut sessions = Vec::new();
    let mut messages = Vec::new();
    let mut sql = String::new();
    for i in 0..45 {
        let model = format!(r#"{{"id":"choice-{i}"}}"#);
        let time = 1700000000 + i % 11;
        sessions.push(Value::Array(vec![
            Value::string(format!("s{i}")),
            Value::string(&model),
            Value::integer(time),
        ]));
        sql.push_str(&format!(
            "INSERT INTO session VALUES('s{i}','{model}',{time});\n"
        ));
    }
    for i in 0..96 {
        let session = if i < 25 { 32 } else { i % 45 };
        let raw = format!(r#"{{"role":"assistant","modelID":"m-{i}"}}"#);
        let time = 1700000000.1234567 + i as f64;
        messages.push(Value::Array(vec![
            Value::string(format!("s{session}")),
            Value::string(&raw),
            Value::Float(time),
        ]));
        sql.push_str(&format!(
            "INSERT INTO message VALUES('s{session}','{raw}',{time});\n"
        ));
    }
    let found = query_opencode(&sql).expect("sqlite rows");
    cases.add(
        "opencode",
        vec![Value::Array(sessions), Value::Array(messages)],
        observations(&found),
    );
    cases.compare();
}

// client_models.py: def collect_clients(now: float | None = None, *, roots: dict[str, Path] | None = None, subagent_feed_path: Path | None = None, subagent_owner_session_id: str | None = None, subagent_source_complete: bool = False) -> tuple[list[dict], list[dict]]
fn rows((clients, sources): m::ClientRows) -> Value {
    Value::Array(vec![Value::Array(clients), Value::Array(sources)])
}

#[test]
// client_models.py: def _project(client: str, observations: list[tuple], now: float) -> tuple[dict, dict]
fn projection_and_cache_match_python() {
    python_version::require_python();
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    let now = 1700000000.0;
    for i in 0..count + 3 {
        let client = if i == 0 {
            "invalid"
        } else {
            *rng.choice(&["codex", "claude", "opencode", "cursor", "grok"])
        };
        let mut items = Vec::new();
        for _ in 0..rng.below(18) {
            items.push(Observation {
                model: rng.choice(&["a", "b", "c", "d", "e"]).to_string(),
                when: now + *rng.choice(&[-1.2345, -0.0004, -5.0, -10.0, 0.0, 0.001, 10.0]),
                source: rng.choice(&["record", "choice", "other"]).to_string(),
                state: rng
                    .choice(&[None, Some("observed"), Some("configured"), Some("other")])
                    .map(str::to_owned),
            });
        }
        if i == 1 {
            items = vec![
                Observation {
                    model: "future".into(),
                    when: now + 1.0,
                    source: "seen".into(),
                    state: None,
                },
                Observation {
                    model: "choice".into(),
                    when: now - 1.0,
                    source: "saved".into(),
                    state: Some("configured".into()),
                },
            ];
        } else if i == 2 {
            items.clear();
        }
        let result = m::project(client, &items, now);
        let answer = match result {
            Ok((row, source)) => {
                let cached = (vec![row.clone()], vec![source.clone()]);
                let sampled = now + *rng.choice(&[-20.0, 0.0, 0.1235, 2.4]);
                let refreshed = m::refresh_cached(&cached, sampled);
                cases.add(
                    "cache",
                    vec![rows(cached), Value::Float(sampled)],
                    refreshed.map_or(Value::Null, rows),
                );
                Value::Array(vec![row, source])
            }
            Err(code) => Value::object(vec![("raised", Value::string(code))]),
        };
        cases.add(
            "project",
            vec![
                Value::string(client),
                observations(&items),
                Value::Float(now),
            ],
            answer,
        );
    }
    cases.compare();
}

// client_models.py: def _roots() -> dict[str, Path]
fn paths(roots: &m::Roots) -> Value {
    Value::Object(
        roots
            .iter()
            .map(|(k, p)| (k.into(), Value::string(p.to_str().expect("UTF-8 path"))))
            .collect(),
    )
}

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
fn fixture_command() -> Command {
    let mut child = Command::new(std::env::current_exe().expect("test binary"));
    child.args([
        "--exact",
        std::thread::current().name().expect("test name"),
        "--nocapture",
    ]);
    child
}

// CPython 3.13, Lib/subprocess.py: def check_returncode(self)
fn assert_fixture_passed(output: Output) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("test result: ok. 1 passed;"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
// client_models.py: def _safe(path: Path, root: Path, *, directory: bool = False) -> bool
fn relative_paths_match_python() {
    const CHILD: &str = "AGIW_CLIENT_MODELS_RELATIVE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let dir = mkdtemp("agiw-client-models-").expect("mkdtemp");
        fs::DirBuilder::new()
            .mode(0o700)
            .create(dir.join("src"))
            .expect("private source directory");
        for file in ["Cargo.toml", "src/lib.rs"] {
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(dir.join(file))
                .expect("private file");
        }
        let output = fixture_command().current_dir(&dir).env(CHILD, "1").output();
        fs::remove_dir_all(dir).expect("remove relative path fixture");
        assert_fixture_passed(output.expect("run relative path fixture"));
        return;
    }
    python_version::require_python();
    let mut cases = Cases::default();
    for (path, root, directory, expected) in [
        ("Cargo.toml", "", false, true),
        ("", ".", true, true),
        (".", "", true, true),
        ("./", "", true, true),
        ("./src/lib.rs", "src", false, true),
        ("src/lib.rs", "./src", false, true),
        ("././src/lib.rs", "src", false, true),
        ("src/lib.rs", "././src", false, true),
        ("././src/lib.rs", "././src", false, true),
        ("./Cargo.toml", "src", false, false),
    ] {
        let safe = m::safe(Path::new(path), Path::new(root), directory);
        assert_eq!(safe, expected, "path {path:?}, root {root:?}");
        cases.add(
            "safe",
            vec![
                Value::string(path),
                Value::string(root),
                Value::Bool(directory),
            ],
            Value::Bool(safe),
        );
    }
    cases.compare();
}

#[test]
// client_models.py: def _roots() -> dict[str, Path]
fn empty_home_matches_python() {
    if std::env::var("HOME").as_deref() != Ok("")
        || std::env::var_os("XDG_DATA_HOME").is_some()
        || std::env::var_os("XDG_CONFIG_HOME").is_some()
    {
        let output = fixture_command()
            .env("HOME", "")
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_CONFIG_HOME")
            .output()
            .expect("run empty HOME fixture");
        assert_fixture_passed(output);
        return;
    }
    python_version::require_python();
    let mut cases = Cases::default();
    cases.add("roots", vec![], paths(&m::roots()));
    cases.compare();
}

#[test]
// client_models.py: def collect_clients(now: float | None = None, *, roots: dict[str, Path] | None = None, subagent_feed_path: Path | None = None, subagent_owner_session_id: str | None = None, subagent_source_complete: bool = False) -> tuple[list[dict], list[dict]]
fn isolated_clients_and_paths_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    cases.add("roots", vec![], paths(&m::roots()));
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let file = root.join("lib.rs");
    let missing = file.join("missing");
    for p in [
        &file,
        &missing,
        &root,
        &root.parent().expect("crate").join("README.md"),
    ] {
        for directory in [false, true] {
            cases.add(
                "safe",
                vec![
                    Value::string(p.to_str().expect("path")),
                    Value::string(root.to_str().expect("root")),
                    Value::Bool(directory),
                ],
                Value::Bool(m::safe(p, &root, directory)),
            );
        }
    }
    let now = 1700000000.0;
    for cursor in [&file, &missing] {
        let fixture = m::Roots::from([
            ("claude".into(), missing.clone()),
            ("codex".into(), missing.clone()),
            ("opencode".into(), missing.clone()),
            ("cursor".into(), cursor.clone()),
        ]);
        cases.add(
            "clients",
            vec![Value::Float(now), paths(&fixture)],
            rows(m::collect_clients(Some(now), Some(&fixture), None, None, false).unwrap()),
        );
    }
    assert!(m::tail_records(&file, &root, m::MAX_TAIL)
        .expect("source fixture")
        .is_empty());
    if m::safe(&file, &root, false) {
        assert!(m::opencode_observations(&file, Instant::now() + Duration::from_secs(2)).is_err());
    }
    cases.compare();
}

#[test]
// client_models.py: def _roots() -> dict[str, Path]
fn unset_home_matches_python() {
    if std::env::var_os("HOME").is_some()
        || std::env::var_os("XDG_DATA_HOME").is_some()
        || std::env::var_os("XDG_CONFIG_HOME").is_some()
    {
        let output = fixture_command()
            .env_remove("HOME")
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_CONFIG_HOME")
            .output()
            .expect("run unset HOME fixture");
        assert_fixture_passed(output);
        return;
    }
    python_version::require_python();
    let mut cases = Cases::default();
    cases.add("roots", vec![], paths(&m::roots()));
    cases.compare();
}

#[test]
// client_models.py: def _timestamp(value: Any) -> float | None
fn one_extra_character_before_the_zone_matches_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    for at in [
        "2024-12-31 22:00:00 +0100",
        "2024-12-31T22:00:00 +01:00",
        "2024-12-31 22:00:00x+01:00",
        "2024-12-31 22:00 +01:00",
        "2024-12-31 22 +01:00",
        "2024-12-31T220000 +0100",
        "2024-12-31T2200 +0100",
        "2024-12-31T22:00:00.123456 +01:00",
        "2024-12-31T22:00:00.1234567 +01:00",
        "2024-12-31T22:00:00 Z",
        "2024-12-31T22:00:00:+01:00",
        "2024-12-31T22:00:00 -0100",
        "2024-12-31T22:00:+01:00",
        "2024-12-31T22:+01:00",
        "2024-12-31T220+01:00",
        "2024-12-31T22:00:00  +01:00",
        "2024-12-31T22:00:00.5 +01:00",
        "2024-12-31T22:00:00.123 +01:00",
        "2024-12-31T22:00:00.+01:00",
        "2024-12-31T22:00:00 ",
        "2024-12-31T22:00:00+01:00 ",
        "2024-12-31T22:00:00é+01:00",
    ] {
        scalar(&mut cases, Value::string(at));
    }
    for clock in [
        "22",
        "2200",
        "22:00",
        "220000",
        "22:00:00",
        "22:00:00.1",
        "22:00:00.12345",
        "22:00:00.123456",
        "220000.123456",
    ] {
        for extra in ["", " ", "x", ":", ".", ",", "0", "  "] {
            for zone in ["+01:00", "-0130", ""] {
                scalar(
                    &mut cases,
                    Value::string(format!("2024-12-31T{}{}{}", clock, extra, zone)),
                );
            }
        }
    }
    cases.compare();
}

#[test]
// client_models.py: def _safe(path: Path, root: Path, *, directory: bool = False) -> bool
fn safe_hard_link_requires_single_link() {
    python_version::require_python();

    let root =
        std::env::temp_dir().join(format!("agiw-orchestrator-mcp-{}-safe", std::process::id()));
    fs::create_dir(&root).unwrap();
    let root = fs::canonicalize(&root).unwrap();

    let single = root.join("single");
    fs::write(&single, b"single").unwrap();
    let first = root.join("first");
    fs::write(&first, b"linked").unwrap();
    let second = root.join("second");
    fs::hard_link(&first, &second).unwrap();

    let mut cases = Cases::default();
    let root_s = root.to_string_lossy().into_owned();

    for (name, path, directory, expected) in [
        ("single", &single, false, true),
        ("first", &first, false, false),
        ("second", &second, false, false),
        ("root", &root, true, true),
    ] {
        let path = path.to_string_lossy().into_owned();
        let safe = m::safe(Path::new(&path), Path::new(&root_s), directory);
        assert_eq!(safe, expected, "{}", name);
        cases.add(
            "safe",
            vec![
                Value::string(&path),
                Value::string(&root_s),
                Value::Bool(directory),
            ],
            Value::Bool(safe),
        );
    }

    cases.compare();

    fs::remove_file(&single).unwrap();
    fs::remove_file(&first).unwrap();
    fs::remove_file(&second).unwrap();
    fs::remove_dir(&root).unwrap();
}

// client_models.py: def collect_clients(now=None, **kwargs)
fn source_error(client: &str, result: std::io::Result<Vec<Observation>>) -> Value {
    match m::project_source(client, result, 1704067201.0) {
        Err(e) => Value::object(vec![
            ("raised", Value::string(e.code)),
            ("message", Value::String(e.message)),
        ]),
        Ok((_, source)) => source,
    }
}

#[test]
// client_models.py: def _opencode_observations(path, deadline)
fn mixed_session_times_escape_collection() {
    let mut cases = Cases::default();
    for times in [
        "1704067200),(2,NULL,'bad'",
        "'s'),(2,NULL,1.5",
        "X'01'),(2,NULL,1",
    ] {
        let sql = format!("INSERT INTO session VALUES(1,NULL,{times});");
        cases.add(
            "source_sql",
            vec![Value::string(&sql)],
            source_error("opencode", query_opencode(&sql)),
        );
    }
    cases.compare();
}

#[test]
// client_models.py: def _tail_records(path, root, limit=_MAX_TAIL)
fn recursive_tail_escapes_collection() {
    let mut cases = Cases::default();
    for (open, close) in [("[", "]"), (r#"{"a":"#, "}")] {
        let line = format!("{}0{}", open.repeat(10001), close.repeat(10001));
        let result = m::parse_tail(line.as_bytes(), false)
            .map(|records| m::record_observations(&records, "claude"));
        cases.add(
            "source_tail",
            vec![hex(line.as_bytes())],
            source_error("claude", result),
        );
    }
    cases.compare();
}
