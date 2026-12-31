mod fuzz_support;
mod oracle_batch;
mod python_version;

use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use agiw_orchestrator_mcp::mem_guard as guard;
use agiw_orchestrator_mcp::mem_guard_common::{self as common, GIB};
use agiw_orchestrator_mcp::mem_guard_consumers as consumers;
use agiw_orchestrator_mcp::mem_guard_events as events;
use agiw_orchestrator_mcp::mem_guard_hooks as hooks;
use agiw_orchestrator_mcp::mem_guard_policy as policy;
use agiw_orchestrator_mcp::mem_guard_probes as probes;
use agiw_orchestrator_mcp::mem_guard_registry as registry;
use agiw_orchestrator_mcp::mem_guard_watchdog::{Resume, Watchdog};
use fuzz_support::{soup, XorShift64Star};
use std::process::Command;

const ORACLE: &str = r#"
import sys, json, stat, os, io, contextlib
from types import SimpleNamespace
sys.path.insert(0, sys.argv[1])
import mem_guard as g
ensure_private_dir = g._ensure_private_dir

def fixture(data, mode=0o600, owner=7, regular=True):
    raw = json.dumps(data, ensure_ascii=False).encode()
    info = SimpleNamespace(st_size=len(raw), st_uid=owner, st_mode=(stat.S_IFREG if regular else stat.S_IFDIR) | mode)
    g.os = SimpleNamespace(**vars(os))
    g.os.open = lambda *a, **kw: 17
    g.os.fstat = lambda fd: info
    stream = io.BytesIO(raw)
    g.os.read = lambda fd, size: stream.read(size)
    g.os.close = lambda fd: None
    g.os.getpid = lambda: 123
    g.os.replace = lambda *a: None
    g.os.unlink = lambda *a: None
    g.os.lstat = lambda path: info
    g._ensure_private_dir = lambda *a: None
    g.secrets = SimpleNamespace(token_hex=lambda n: "fixture")
    written = []
    g._write_all = lambda fd, data: written.append(data.decode())
    return written

def run(kind, args):
    if kind == "status_text":
        return g._status_text(*args)
    if kind == "text":
        s, limit = args
        argv = []
        g.OsascriptNotifier(lambda a, **kw: argv.extend(a))(s,s)
        return [g._clean_text(s,limit), g.OsascriptNotifier._arg(s,limit), argv]
    if kind == "numbers":
        v, = args
        return [g._int_in(v,-10,10), g._number_in(v,-10,10), g._bytes_or_none(v),
                g.gb(v if type(v) in (int,float) else None), g._kind_and_need(v,None)]
    if kind == "dumps":
        return g._dumps(args[0]).decode()
    if kind == "journal":
        event, now, size = args
        out = fixture({})
        rotated = []
        errors = []
        g._debug_once = lambda key, exc: errors.append(type(exc).__name__.upper())
        g.os.lstat = lambda path: SimpleNamespace(st_size=size)
        g.os.replace = lambda *a: rotated.append(True)
        ok = g.Journal("fixture",lambda: now).write(event)
        return [out[0], bool(rotated)] if ok else {"raised":errors[0]}
    if kind == "config":
        fixture(args[0])
        return g.load_config("fixture",uid=7)
    if kind == "private":
        directory, owner, mode = args
        fixture({},mode,owner,not directory)
        modes = []
        g.os.makedirs = lambda *a,**kw:None
        g.os.chmod = lambda path,mode:modes.append(mode)
        ensure_private_dir("fixture",7)
        return modes[0] if modes else None
    if kind == "metadata":
        regular,owner,size = args
        fixture({"floor_gib":5},owner=owner,regular=regular)
        g.os.fstat(17).st_size = size
        return g.load_config("fixture",uid=7)
    if kind == "small":
        text,regular,owner,limit = args
        fixture({},owner=owner,regular=regular)
        data = text.encode()
        g.os.fstat(17).st_size = len(data)
        g.os.read = lambda fd,size:data[:size]
        return g._read_small_json("fixture",limit,7)
    if kind == "policy":
        state, cfg, need, work, evidence = args
        ev = None
        if evidence is not None:
            first, window, age, same = evidence
            ev = g.SwapEvidence(first, state if same else dict(state), window, age)
        full = g._cfg(cfg)
        return [g.classify(state,cfg,swap_evidence=ev),
                g.admit(need,work,state,cfg,swap_evidence=ev).to_dict(),
                g._swap_sample_eligible(state,full), g._swap_only_tight(state,full),
                g._quiet_swap_evidence(state,full,ev),g._source_note(state)]
    if kind == "vm":
        return g.parse_vm_stat(*args)
    if kind == "swap":
        return g.parse_swapusage_text(*args)
    if kind == "xsw":
        return g.parse_xsw_usage(bytes(args[0]))
    if kind == "sim":
        return g.parse_simctl_booted(*args)
    if kind == "ps":
        return g.parse_ps(*args)
    if kind == "probe":
        raw, text = args
        p = g.Probes(sysctl=lambda *a:bytes(raw), runner=lambda *a,**kw:SimpleNamespace(returncode=0,stdout=text))
        return [p._int("fixture"), p.swap(), p._memory_pressure_percent(), p.page_size()]
    if kind == "level":
        state, now, mode, owner, regular = args
        out = fixture({},mode,owner,regular)
        f = g.LevelFile("fixture",uid=7,clock=lambda:100.1235)
        record = json.loads(out[0]) if f.write(state) else None
        if record is None:
            return [g._level_fields(state),None,None]
        fixture(record,mode,owner,regular)
        f._clock = lambda: now
        return [g._level_fields(state),record,f.read()]
    if kind == "read":
        state, level, percent = args
        p = g.Probes(wall=lambda:state.get("sampledAt"),level_file=SimpleNamespace(read=lambda:level),memory_pressure=True)
        p._memory_pressure_percent = lambda:percent
        p.pressure = lambda:state.get("pressure")
        p.available_percent = lambda:state.get("availablePercent")
        p.ram_bytes = lambda:state.get("ramBytes")
        p.swap = lambda:(state.get("swapTotalBytes"),state.get("swapUsedBytes"))
        p.vm_stat = lambda:state.get("vmStat")
        p.vm_free = lambda:state.get("vmFreeBytes")
        p._cache["vm_stat"] = (state.get("vmStatSampledAt"),None)
        return p.read(state.get("gpuAllocBytes"))
    if kind == "consumers":
        ps, models, sims, gpu, top, pair, live, paused = args
        rows = g.parse_ps(ps)
        groups = g.group_consumers(rows,models=models,simulators=sims,gpu_alloc_bytes=gpu,top_other=top)
        return [groups,[g.describe_consumer(row) for row in groups],
                g.suggestions(groups,models,paused,route_pair=pair,route_live=live),
                g._loaded_model_ids(models),g._loaded_mac_models(models),sorted(g._route_candidates(models))]
    if kind == "snapshot":
        state, rows, paused, models, pair, live = args
        block = g.memory_block(state,consumers=rows,paused=paused,models=models,route_pair=pair,route_live=live)
        probes = SimpleNamespace(read=lambda *a:state,consumers=lambda **kw:rows)
        check = g.check(4*g.GiB,probes=probes,models=models)
        monitor = g.Guard(cfg={},probes=probes,registry=SimpleNamespace(paused=lambda:paused),watchdog=False)
        return [block,g._status_text(block),g.STATUS_EXIT[block["level"]],check.to_dict(),monitor.sample()[1]]
    if kind == "unknown":
        return [g.unknown_block(*args),g.Guard._source("unavailable","Memory probes failed")]
    if kind == "shell":
        command, = args
        return [g._shell_text(command),g._may_be_guarded(command),list(g._simple_commands(command))]
    if kind == "hook":
        payload,state,rows = args
        match = g.hook_match(payload)
        result = g.hook_decide(payload,SimpleNamespace(read=lambda:state,consumers=lambda **kw:rows))
        return [match,[result[0].to_dict(),result[1],g.hook_message(*result)] if result else None]
    if kind == "cmd_hook":
        stream = io.BytesIO(args[0].encode())
        ctx = SimpleNamespace(stdin=stream,stderr=io.StringIO(),
            registry=SimpleNamespace(resume_overdue=lambda:[]),
            probes=SimpleNamespace(read=lambda:{"pressure":1,"ramBytes":64*g.GiB,"availablePercent":90}),
            level_file=SimpleNamespace(write=lambda s:None),cfg={},gpu=None)
        return g._cmd_hook(ctx)
    if kind == "pid":
        return g._valid_pid(*args)
    if kind == "start":
        recorded,current = args
        return [g._start_epoch(current),g.same_start(recorded,current)]
    if kind == "entry":
        return [g.Registry._valid_entry(*args),g.Registry._valid_member(*args)]
    if kind == "tree":
        stdout,root,limit = args
        r = g.Registry("fixture",pid=42,uid=501,runner=lambda *a,**kw:SimpleNamespace(stdout=stdout,returncode=0))
        tree = r.tree()
        if tree is None:
            return None
        return [sorted(tree.items()),sorted(r._protected(tree)),r._descends_from(tree,99,root),r._descendants(tree,root,limit)]
    if kind == "identities":
        stdout,stderr,rc = args
        r = g.Registry("fixture",pid=42,uid=501,runner=lambda *a,**kw:SimpleNamespace(stdout=stdout,stderr=stderr,returncode=rc))
        ids = r._identities_ps([42,99])
        return sorted(ids.items()) if ids is not None else None
    if kind == "paused":
        data,now,ids = args
        fixture(data)
        r = g.Registry("fixture",clock=lambda:now,pid=42,uid=7,runner=lambda:None)
        r.identities = lambda pids:None if ids is None else {int(k):v for k,v in ids.items()}
        r.resume = lambda due:sorted(due)
        jobs = r._read_paused()
        r._read_paused = lambda:jobs
        return [jobs,r.paused(),r.resume_overdue()]
    if kind == "identity":
        member,current,root,closing = args
        r = g.Registry("fixture",pid=42,uid=501,runner=lambda:None)
        ids = {} if current is None else {99:current}
        r.identities = lambda pids:ids
        r._pausable_fd = lambda:contextlib.nullcontext(17)
        r._entries = lambda fd:[("99.json",member,10)]
        r._unlink_if_same = lambda *a:None
        r._read_paused = lambda:[{"pid":root,"members":[member]}]
        r._write_paused = lambda jobs:None
        r._signal = lambda *a:"sent"
        if closing:
            r._closing.set()
        stop = r._stop_member(member,root,{99:(50,501)})
        resumed = r._resume_locked(None,ids,{99})[0]["resumed"]
        return [r.list_pausable(),stop,bool(resumed)]
    if kind == "fits":
        record,job = args
        return len(record)<g._MAX_ENTRIES and len(g._dumps({"schemaVersion":1,"jobs":record+[job]})) <= g._PAUSED_MAX
    if kind == "register":
        pid,label,tree,identity = args
        fixture({})
        g.os.path = SimpleNamespace(lexists=lambda p:False)
        g._write_file = lambda *a,**kw:None
        r = g.Registry("fixture",pid=42,uid=501,runner=lambda:None,clock=lambda:1.2345)
        r._lock = contextlib.nullcontext
        r.tree = lambda:{int(k):v for k,v in tree.items()} if tree is not None else None
        r.identities = lambda pids:{} if identity is None else {pid:identity}
        return r.register(pid,label)
    if kind == "watch":
        cfg,ticks = args
        watch = g.Watchdog(cfg=cfg)
        results = []
        for now,state,entries,paused in ticks:
            calls = []
            def pause(**kw):
                calls.append("pause")
                return paused[:1]
            def resume(pids,**kw):
                calls.append(None if pids is None else sorted(pids))
                return [j for j in paused if pids is None or j["pid"] in pids]
            watch.clock = lambda:now
            watch.registry = SimpleNamespace(has_entries=lambda:calls.append("entries") or entries,paused_jobs=lambda:paused,
                pause_all=pause,resume=resume,hold=lambda *a:None)
            results.append([watch.tick(state),calls,sorted(watch._exempt)])
        return results
    raise AssertionError(kind)

for line in sys.stdin:
    kind,args = json.loads(line)
    try:
        answer = run(kind,args)
    except (g.RegistryError,ValueError,AttributeError,RecursionError,OverflowError) as exc:
        answer = {"raised":type(exc).__name__.upper()}
    print(json.dumps(answer, sort_keys=True, separators=(",",":")))
"#;

#[derive(Default)]
struct Cases {
    input: String,
    answers: Vec<String>,
}

impl Cases {
    // mem_guard_common.py: def _dumps(obj)
    fn add(&mut self, kind: &str, args: Vec<Value>, answer: Value) {
        let case = Value::Array(vec![Value::string(kind), Value::Array(args)]);
        self.input
            .push_str(&json::dumps(&case, json::DUMPS_COMPACT));
        self.input.push('\n');
        self.answers
            .push(json::dumps(&answer, json::DUMPS_COMPACT_SORTED));
    }

    // mem_guard_common.py: def _dumps(obj)
    fn compare(self) {
        let stdout = oracle_batch::run(
            Command::new(oracle_batch::python())
                .args([
                    "-I",
                    "-B",
                    "-c",
                    ORACLE,
                    concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
                ])
                .env("TZ", "UTC0"),
            &self.input,
        );
        assert_eq!(stdout.lines().count(), self.answers.len());
        for ((input, expected), actual) in self.input.lines().zip(stdout.lines()).zip(self.answers)
        {
            assert_eq!(actual, expected, "case {input}");
        }
    }
}

// mem_guard_common.py: def _read_small_json(path, limit, uid, *, dir_fd=None, inode=None)
fn parse(text: &str) -> Value {
    match json::loads(text, json::LOADS) {
        Parsed::Value(value) => value,
        _ => panic!("fixture {text:?}"),
    }
}

// mem_guard_common.py: def _dumps(obj)
fn outcome<T>(result: Result<T, &'static str>, convert: impl FnOnce(T) -> Value) -> Value {
    match result {
        Ok(value) => convert(value),
        Err(code) => Value::object(vec![("raised", Value::string(code))]),
    }
}

// mem_guard_common.py: def _int_in(value, low, high)
fn integer(value: Option<i128>) -> Value {
    value.map_or(Value::Null, Value::integer)
}

// mem_guard_policy.py: def classify(state, cfg=None, *, swap_evidence=None)
fn strings(values: Vec<impl Into<json::PyStr>>) -> Value {
    Value::Array(values.into_iter().map(Value::string).collect())
}

// mem_guard_policy.py: def classify(state, cfg=None, *, swap_evidence=None)
fn corpus() -> (XorShift64Star, usize) {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_A61F, |s| s.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(500, |s| s.parse().expect("cases"));
    (XorShift64Star::new(seed), count)
}

#[test]
// mem_guard_common.py: def _clean_text(value, limit)
fn common_and_events_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    let (mut rng, count) = corpus();
    let mut texts = vec![
        Value::Null,
        Value::Bool(false),
        Value::string(" - -- "),
        Value::string(" \t\n- a \u{e000}\u{378}b\u{200d}"),
        Value::string("é😀".repeat(250)),
    ];
    texts.extend((0..count).map(|_| Value::string(soup(&mut rng, 32))));
    for text in texts {
        let limit = rng.below(60);
        let answer = Value::Array(vec![
            Value::string(common::clean_text(Some(&text), limit)),
            Value::string(events::arg(&text, limit)),
            strings(events::osascript_args(&text, &text)),
        ]);
        cases.add(
            "text",
            vec![text.clone(), Value::integer(limit as i128)],
            answer,
        );
        let now = *rng.choice(&[0.0005, 1.2345, 110.9999, -0.0001, 1_779_241_723.125]);
        let size = events::JOURNAL_MAX - 1 + rng.below(3);
        let mut event = Value::object(vec![("type", text), ("a", Value::integer(12))]);
        if rng.below(3) == 0 {
            event.set("at", Value::string("override"));
        }
        let line = events::journal_line(&event, now).expect("journal line");
        cases.add(
            "journal",
            vec![event, Value::Float(now), Value::integer(size as i128)],
            Value::Array(vec![
                Value::string(line),
                Value::Bool(events::should_rotate(Some(size), events::JOURNAL_MAX)),
            ]),
        );
    }
    for text in [
        "null",
        "true",
        "false",
        "-10",
        "10.0",
        "10",
        "-0.0",
        "0",
        "1.5",
        "-11",
        "2147483647.9",
        "2147483648",
        "1125899906842624",
        "4503599627370496",
        "4503599627370497",
        "NaN",
        "Infinity",
        "-Infinity",
        r#"{"z":1,"a":[-Infinity]}"#,
        r#"{"y":"hé","a":2}"#,
    ] {
        let v = parse(text);
        let (kind, need) = policy::kind_and_need(&v, None).unwrap();
        let answer = Value::Array(vec![
            integer(common::int_in(Some(&v), -10, 10)),
            common::checked_number_in(Some(&v), -10.0, 10.0)
                .unwrap()
                .map_or(Value::Null, Value::Float),
            integer(common::bytes_or_none(Some(&v))),
            Value::string(common::gb(common::number(Some(&v)))),
            Value::Array(vec![Value::string(kind), Value::integer(need)]),
        ]);
        cases.add("numbers", vec![v.clone()], answer);
        cases.add(
            "dumps",
            vec![v.clone()],
            outcome(common::dumps(&v), |s| {
                Value::string(String::from_utf8(s).expect("utf8"))
            }),
        );
    }
    cases.compare();
}

// mem_guard_policy.py: def admit(need_bytes, kind=None, state=None, cfg=None, *, swap_evidence=None)
fn policy_case(
    cases: &mut Cases,
    state: &Value,
    cfg: &Value,
    need: &Value,
    kind: Option<&str>,
    confirmation: Option<(&Value, f64, f64, bool)>,
) {
    let copy = state.clone();
    let evidence =
        confirmation.map(
            |(first, window_seconds, age_seconds, same)| policy::SwapEvidence {
                first,
                second: if same { state } else { &copy },
                window_seconds,
                age_seconds,
            },
        );
    let full = policy::cfg(Some(cfg));
    let (level, reasons) = policy::classify(state, Some(cfg), evidence.as_ref()).unwrap();
    let decision = policy::admit(need, kind, state, Some(cfg), evidence.as_ref());
    let args = vec![
        state.clone(),
        cfg.clone(),
        need.clone(),
        kind.map_or(Value::Null, Value::string),
        confirmation.map_or(Value::Null, |(first, window, age, same)| {
            Value::Array(vec![
                first.clone(),
                Value::Float(window),
                Value::Float(age),
                Value::Bool(same),
            ])
        }),
    ];
    let answer = Value::Array(vec![
        Value::Array(vec![Value::string(level), strings(reasons)]),
        decision.to_dict(),
        Value::Bool(policy::swap_sample_eligible(state, &full).unwrap()),
        Value::Bool(policy::swap_only_tight(state, &full).unwrap()),
        Value::Bool(policy::quiet_swap_evidence(state, &full, evidence.as_ref()).unwrap()),
        Value::string(guard::source_note(state).unwrap()),
    ]);
    cases.add("policy", args, answer);
}

#[test]
// mem_guard_policy.py: def classify(state, cfg=None, *, swap_evidence=None)
fn policy_and_admission_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    let (mut rng, count) = corpus();
    for raw in [
        "{}",
        "null",
        "[]",
        r#"{"notifications":0,"floor_gib":true,"extra":"x","max_pause_seconds":59.5,"watch_available_percent":101}"#,
        r#"{"notifications":false,"floor_gib":0,"max_pause_seconds":86400,"watch_available_percent":100,"floor_fraction":0.9,"notes":[2]}"#,
        r#"{"critical_swap_fraction":NaN,"critical_available_percent":Infinity,"pause_after_seconds":1}"#,
        &format!(r#"{{"max_pause_seconds":{}}}"#, "9".repeat(400)),
        &format!(r#"{{"notifications":{0},"unknown":{0}}}"#, "9".repeat(400)),
    ] {
        let raw = parse(raw);
        cases.add(
            "config",
            vec![raw.clone()],
            outcome(policy::load_config(Some(&raw)).map_err(|e| e.code()), |v| v),
        );
    }
    let custom = parse(
        r#"{"floor_fraction":0.25,"floor_gib":2,"tight_available_percent":30,"notes":["override",true,10]}"#,
    );
    policy_case(
        &mut cases,
        &parse(r#"{"pressure":2,"levelSource":"memory_pressure"}"#),
        &parse(r#"{"notes":"x\ud800y\udfff"}"#),
        &Value::integer(GIB),
        None,
        None,
    );
    for pressure in ["true", "null", "1", "2", "3", "4", "1.0"] {
        for available in [
            "null", "0", "9.5", "10", "19.5", "20", "34.9", "35", "50", "100",
        ] {
            for size in [GIB, 2 * GIB, 4 * GIB] {
                let state = Value::object(vec![
                    ("pressure", parse(pressure)),
                    ("availablePercent", parse(available)),
                    ("ramBytes", Value::integer(16 * GIB)),
                ]);
                policy_case(
                    &mut cases,
                    &state,
                    &Value::Null,
                    &Value::integer(size),
                    None,
                    None,
                );
            }
        }
    }
    for state in [
        "null",
        "true",
        "42",
        r#""not a dict""#,
        r#"{"pressure":null,"swapUsedBytes":512,"ramBytes":1024,"vmFreeBytes":0,"compressedBytes":512}"#,
    ] {
        for size in [GIB, 2 * GIB] {
            policy_case(
                &mut cases,
                &parse(state),
                &custom,
                &Value::integer(size),
                None,
                None,
            );
        }
    }
    for _ in 0..count {
        let mut state = Value::object(Vec::new());
        for key in [
            "ramBytes",
            "swapUsedBytes",
            "compressedBytes",
            "vmFreeBytes",
        ] {
            let n = *rng.choice(&[0, 1, 4, 8, 10, 16, 20, 32, 64]);
            let v = match rng.below(10) {
                0 => Value::Null,
                1 => Value::Bool(true),
                2 => Value::Float(2.0),
                _ => Value::integer(n * GIB),
            };
            state.set(key, v);
        }
        state.set("pressure", Value::integer(rng.below(6) as i128));
        state.set(
            "availablePercent",
            parse(rng.choice(&[
                "null", "0", "10", "19.5", "25", "35", "90", "101", "-1", "NaN", "true",
            ])),
        );
        state.set(
            "levelSource",
            Value::string(rng.choice(&["sysctl", "level-file", "memory_pressure", ""])),
        );
        state.set("levelAgeSeconds", Value::Float(rng.below(10) as f64 / 2.0));
        let need = parse(rng.choice(&[
            "null",
            "false",
            "-1",
            "0.99",
            "1073741824",
            "2147483648",
            "NaN",
            "1125899906842625",
        ]));
        let work = *rng.choice(&[None, Some("heavy"), Some("light"), Some("unknown")]);
        policy_case(
            &mut cases,
            &state,
            rng.choice(&[custom.clone(), Value::Null]),
            &need,
            work,
            None,
        );
    }
    cases.compare();
}

#[test]
// mem_guard_policy.py: def _quiet_swap_evidence(state, cfg, evidence)
fn quiet_swap_requires_fresh_evidence_for_this_sample() {
    python_version::require_python();
    let first = parse(
        r#"{"levelSource":"sysctl","ramBytes":68719476736,"pressure":1,"availablePercent":50,"swapUsedBytes":17179869184,"vmFreeBytes":21474836480,"swapInBytes":100,"swapOutBytes":10,"vmStatSampledAt":15.0}"#,
    );
    let mut second = first.clone();
    second.set("vmStatSampledAt", Value::Float(20.0));
    let mut cases = Cases::default();
    let mut add = |s: &Value, f: &Value, window, age, same| {
        policy_case(
            &mut cases,
            s,
            &Value::Null,
            &Value::integer(4 * GIB),
            Some("heavy"),
            Some((f, window, age, same)),
        )
    };
    for (window, age, same) in [
        (5.0, 0.0, true),
        (15.0, 1.0, true),
        (4.999, 0.0, true),
        (15.01, 0.0, true),
        (5.1, -0.01, true),
        (5.1, 1.01, true),
        (5.1, 0.0, false),
    ] {
        add(&second, &first, window, age, same);
    }
    for (key, value) in [
        ("swapInBytes", "1048676"),
        ("swapInBytes", "1048677"),
        ("swapInBytes", "99"),
        ("swapOutBytes", "11"),
        ("swapUsedBytes", "17179869185"),
        ("swapUsedBytes", "34359738368"),
        ("vmStatSampledAt", "15.0"),
        ("vmFreeBytes", "21474836479"),
        ("availablePercent", "49.99"),
        ("pressure", "2"),
        ("levelSource", r#""level-file""#),
        ("ramBytes", "68719476735"),
        ("compressedBytes", "42949672960"),
    ] {
        for field in [parse(value), Value::Null] {
            let mut s = second.clone();
            s.set(key, field.clone());
            add(&s, &first, 5.1, 0.0, true);
            let mut f = first.clone();
            f.set(key, field);
            add(&second, &f, 5.1, 0.0, true);
        }
    }
    cases.compare();
}

// mem_guard_probes.py: def parse_swapusage_text(text)
fn swap_pair((total, used): (i128, i128)) -> Value {
    Value::Array(vec![Value::integer(total), Value::integer(used)])
}

// mem_guard_probes.py: def parse_xsw_usage(raw)
fn bytes(raw: &[u8]) -> Value {
    Value::Array(raw.iter().map(|&b| Value::integer(i128::from(b))).collect())
}

#[test]
// mem_guard_probes.py: def parse_vm_stat(text, page_size=None)
fn probe_parsers_match_python() {
    python_version::require_python();
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    let mut texts = vec![
        "page size of 16384 bytes\n\"Pages free\": 2.\nSwapins: \n٣.\nSwapouts: 1099511627776.\n".to_string(),
        "page size of 8193 bytes\nPages free: 3.\n".into(),
        "Pages wired down: 2.\nPages occupied by compressor: 300.\r\nPages free: 4.\nPages free: 0.".into(),
        "total = 17408.00M used = 15695.25M free = 1712.75M (encrypted)".into(),
        "total = 12.5 used=13.5".into(),"total=1M used=2M".into(),"total=1M used=2097153".into(),
        "total = ٢G used=٣٠٠K".into(),"total=0.. used=0".into(),
        format!("total = {}T used = 0M", "9".repeat(297)),
        format!("total = 1G used = {}", "9".repeat(309)),
        "1 2  \t\n3 4 \n５ ２ /LM Studio".into(),
        "System-wide memory free percentage: 100%".into(), "System-wide memory free percentage: 101%".into(),
        "-4096".into()," 8192 \n".into(),"１２３".into(),
    ];
    for _ in 0..count {
        let n = rng.below(99999);
        let junk = soup(&mut rng, 6);
        let text = match rng.below(5) {
            0 => format!(
                "page size of {} bytes\nPages free: {n}.\nSwapouts: {junk}\nSwapins: {n}.",
                rng.choice(&[4096, 8192, 16384, 65536, 1024])
            ),
            1 => format!(
                "{junk} total = {n}.5{} used = {}.5{}",
                rng.choice(&["", "M", "G", "T", "K"]),
                rng.below(1000),
                rng.choice(&["", "T", "G", "M"])
            ),
            2 => format!("{n} 010 /proc/{junk}\n{junk}\n 22 {n}\tcmd"),
            3 => format!(
                "{junk}System-wide memory free percentage: {}%",
                rng.below(120)
            ),
            _ => junk,
        };
        texts.push(text);
    }
    for text in texts {
        let page = *rng.choice(&[Some(4096), None, Some(1234), Some(65536)]);
        cases.add(
            "vm",
            vec![Value::string(&text), integer(page)],
            outcome(probes::parse_vm_stat(&text, page), |v| v),
        );
        cases.add(
            "swap",
            vec![Value::string(&text)],
            outcome(probes::parse_swapusage_text(&text), swap_pair),
        );
        let rows = probes::parse_ps(&text)
            .into_iter()
            .map(|(pid, rss, comm)| {
                Value::Array(vec![
                    Value::integer(pid),
                    Value::integer(rss),
                    Value::string(comm),
                ])
            })
            .collect();
        cases.add("ps", vec![Value::string(&text)], Value::Array(rows));
        let raw = match rng.below(6) {
            0 => (-1234i32).to_ne_bytes().to_vec(),
            1 => u64::MAX.to_ne_bytes().to_vec(),
            2 => vec![0; 32],
            _ => vec![],
        };
        let n = probes::sysctl_int(&raw, &text);
        cases.add(
            "probe",
            vec![bytes(&raw), Value::string(&text)],
            outcome(probes::swap(&raw, &text), |swap| {
                Value::Array(vec![
                    integer(n),
                    swap.map_or(Value::Null, swap_pair),
                    integer(probes::memory_pressure_percent(&text)),
                    integer(probes::page_size(n)),
                ])
            }),
        );
    }
    for (total, used, len) in [
        (0_u64, 0_u64, 0),
        (1, 1, 31),
        (1, 1, 32),
        (0, 1, 32),
        (1 << 50, 1, 33),
        ((1 << 50) + 1, 1, 32),
        (u64::MAX, 0, 32),
    ] {
        let mut raw = vec![0; 34];
        raw[..8].copy_from_slice(&total.to_ne_bytes());
        raw[16..24].copy_from_slice(&used.to_ne_bytes());
        raw.truncate(len);
        cases.add(
            "xsw",
            vec![bytes(&raw)],
            outcome(probes::parse_xsw_usage(&raw), swap_pair),
        );
    }
    for text in [
        "null",
        "{}",
        r#"{"devices":42}"#,
        "{",
        r#"{"devices":{"iOS":[0,{"state":"Booted","name":"  Test \n Phone "},{"state":"Shutdown","name":"X"}],"other":"bad"}}"#,
    ] {
        cases.add(
            "sim",
            vec![Value::string(text)],
            outcome(probes::parse_simctl_booted(text), strings),
        );
    }
    cases.compare();
}

#[test]
// mem_guard_probes.py: def read(self, gpu_alloc_bytes=None)
fn level_validation_and_fallback_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    for state in [
        "{}",
        r#"{"levelSource":"sysctl","pressure":3,"availablePercent":true}"#,
        r#"{"levelSource":"memory_pressure","availablePercent":85}"#,
        r#"{"levelSource":"sysctl","pressure":1,"ramBytes":34359738368,"swapUsedBytes":-1,"swapTotalBytes":128,"availablePercent":0}"#,
    ] {
        let state = parse(state);
        for (now, mode, owner, regular) in [
            (99.124, 0o600, 7, true),
            (99.12, 0o600, 7, true),
            (103.124, 0o600, 7, true),
            (103.125, 0o600, 7, true),
            (100.5, 0o644, 7, true),
            (100.5, 0o600, 5, true),
            (100.5, 0o600, 7, false),
            (100.5, 0o600, 7, true),
        ] {
            let record = probes::level_record(&state, 100.1235, 123);
            let level = record.as_ref().and_then(|v| {
                probes::parse_level_file(
                    &common::dumps(v).expect("record"),
                    regular,
                    owner,
                    7,
                    mode,
                    now,
                    3.0,
                )
                .unwrap()
            });
            cases.add(
                "level",
                vec![
                    state.clone(),
                    Value::Float(now),
                    Value::integer(mode.into()),
                    Value::integer(owner.into()),
                    Value::Bool(regular),
                ],
                Value::Array(vec![
                    probes::level_fields(&state),
                    record.unwrap_or(Value::Null),
                    level.unwrap_or(Value::Null),
                ]),
            );
        }
    }
    let fresh = parse(
        r#"{"ageSeconds":1.25,"pressure":2,"availablePercent":31,"ramBytes":8589934592,"swapUsedBytes":0,"swapTotalBytes":4096}"#,
    );
    for state in [
        "{}",
        r#"{"ramBytes":4294967296,"swapTotalBytes":8192,"gpuAllocBytes":false}"#,
        r#"{"pressure":4,"gpuAllocBytes":0,"vmFreeBytes":1,"vmStat":{"swapInBytes":256,"wiredBytes":0},"vmStatSampledAt":25.0,"sampledAt":30.1}"#,
        r#"{"availablePercent":0}"#,
    ] {
        let state = parse(state);
        for level in [None, Some(&fresh)] {
            for pct in [None, Some(0), Some(75)] {
                cases.add(
                    "read",
                    vec![
                        state.clone(),
                        level.cloned().unwrap_or(Value::Null),
                        integer(pct),
                    ],
                    probes::read(&state, level, pct),
                );
            }
        }
    }
    cases.compare();
}

#[test]
// mem_guard_consumers.py: def group_consumers(rows, *, models=None, simulators=None, gpu_alloc_bytes=None, top_other=3)
fn grouping_routes_and_snapshots_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    let ps = "1 200 /LM Studio\n2 250 /CoreSimulator/Chrome\n3 150 /lms\n4 333 Chrome\n5 10 /codex\n6 333 /a/other\n7 11 /a/last\n8 333 /b/another\n9 89 Claude\n10 1 /b/other";
    let rows = probes::parse_ps(ps);
    let pair = parse(r#"{"STRASSE":"author","B":"reviewer","D":"bogus"}"#);
    let Value::String(lone) = &parse(r#""\ud800""#) else {
        unreachable!()
    };
    let sims = vec![
        "Test Phone".into(),
        "Test Tablet".into(),
        "A".repeat(100).into(),
        "Other".into(),
    ];
    let gpu = Value::integer(4 * GIB);
    let a = parse(r#"{"id":"Straße","loaded":true,"state":"idle","sizeBytes":700000}"#);
    let b = parse(r#"{"id":"B","loaded":true,"state":"idle","sizeBytes":100000}"#);
    for (models, sims) in [
        None,
        Some(vec![]),
        Some(vec![a.clone(), b.clone()]),
        Some(vec![
            a.clone(),
            b.clone(),
            parse(r#"{"id":"C","loaded":true,"state":"busy"}"#),
        ]),
        Some(vec![
            a.clone(),
            b.clone(),
            parse(r#"{"id":"D","modelKey":"embed-A","loaded":true,"state":"idle","sizeBytes":0}"#),
            parse(r#"{"id":"E","loaded":true,"host":"pc","state":"idle"}"#),
            parse(r#"{"id":"F","loaded":true,"representedByInstances":true}"#),
            Value::Null,
        ]),
        Some(vec![a.clone(); 10]),
    ]
    .into_iter()
    .map(|models| (models, sims.clone()))
    .chain([(None, vec![lone.repeat(66)])])
    {
        for top in [-1, 2, 5] {
            let groups =
                consumers::group_consumers(&rows, models.as_deref(), Some(&sims), Some(&gpu), top);
            let (count, total) =
                consumers::loaded_mac_models(models.as_deref().unwrap_or_default());
            let mut candidates = consumers::route_candidates(models.iter().flatten())
                .into_iter()
                .collect::<Vec<_>>();
            candidates.sort();
            let models_arg = models.clone().map_or(Value::Null, Value::Array);
            for live in [false, true] {
                let tips = consumers::suggestions(&groups, models.as_deref(), 1, Some(&pair), live);
                cases.add(
                    "consumers",
                    vec![
                        Value::string(ps),
                        models_arg.clone(),
                        strings(sims.clone()),
                        gpu.clone(),
                        Value::integer(top),
                        pair.clone(),
                        Value::Bool(live),
                        Value::integer(1),
                    ],
                    Value::Array(vec![
                        Value::Array(groups.clone()),
                        strings(groups.iter().map(consumers::describe_consumer).collect()),
                        strings(tips),
                        strings(consumers::loaded_model_ids(models.as_deref())),
                        Value::Array(vec![Value::integer(count as i128), integer(total)]),
                        strings(candidates.clone()),
                    ]),
                );
                let paused = vec![parse(r#"{"label":"work","pid":55}"#)];
                for state in [
                    "{}",
                    r#"{"pressure":1,"availablePercent":50,"ramBytes":68719476736}"#,
                    r#"{"pressure":2,"availablePercent":23.5,"gpuAllocBytes":0,"sampledAt":16.0}"#,
                    r#"{"pressure":4,"availablePercent":1}"#,
                    r#"{"pressure":1,"availablePercent":25}"#,
                ] {
                    let state = parse(state);
                    let block = guard::memory_block(
                        &state,
                        None,
                        &groups,
                        &paused,
                        models.as_deref(),
                        Some(&pair),
                        live,
                    )
                    .unwrap();
                    let level = common::py_str(block.get("level"));
                    let decision = guard::check(
                        &Value::integer(4 * GIB),
                        None,
                        Some(&state),
                        None,
                        &groups,
                        models.as_deref(),
                    );
                    cases.add(
                        "snapshot",
                        vec![
                            state,
                            Value::Array(groups.clone()),
                            Value::Array(paused.clone()),
                            models_arg.clone(),
                            pair.clone(),
                            Value::Bool(live),
                        ],
                        Value::Array(vec![
                            block.clone(),
                            Value::string(guard::status_text(&block)),
                            Value::integer(guard::status_exit(&level).into()),
                            decision.to_dict(),
                            guard::sample_source(Some(&block)),
                        ]),
                    );
                }
            }
        }
    }
    cases.add(
        "unknown",
        vec![Value::Float(42.5), Value::string("probe failure")],
        Value::Array(vec![
            guard::unknown_block(42.5, "probe failure"),
            guard::sample_source(None),
        ]),
    );
    cases.compare();
}

// mem_guard.py: def hook_decide(payload, probes, cfg=None, gpu=None, publish=None)
fn hook_case(cases: &mut Cases, payload: Value, state: &Value, rows: &[Value]) {
    let answer = outcome(hooks::hook_match(&payload), |matched| {
        let pair = matched.map_or(Value::Null, |(what, category)| {
            Value::Array(vec![Value::string(what), Value::string(category)])
        });
        let decision = guard::hook_decide(&payload, state, None).expect("already matched");
        let result = decision.map_or(Value::Null, |(decision, what)| {
            let message = guard::hook_message(&decision, &what, rows);
            Value::Array(vec![
                decision.to_dict(),
                Value::string(what),
                Value::string(message),
            ])
        });
        Value::Array(vec![pair, result])
    });
    cases.add(
        "hook",
        vec![payload, state.clone(), Value::Array(rows.to_vec())],
        answer,
    );
}

#[test]
// mem_guard.py: def hook_match(payload)
fn hook_commands_and_refusals_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    let (mut rng, count) = corpus();
    let mut commands = vec![
        "echo hello",
        "docker --context dev compose -f build.yml up -d",
        "docker run --help",
        "docker run --name --help alpine",
        "docker run --bad-flag example",
        "env CI=true xcodebuild -list",
        "xcodebuild build; lms load model",
        "lms load 'unfinished",
        "echo 'unfinished",
        "cat <<-'EOF'\n\tdocker run app\n\tEOF\ncodex review",
        "eval 'npm run build'",
        "xargs -P 2 -n 1 docker run",
        "do\\cker run app",
        "xcrun simctl boot test",
        "sh -c 'docker compose up'",
        "echo ok # docker run example",
        "npm run build && bash -c 'mlx_lm.server'",
        "open -a Simulator",
        "d'o'cker compose run web",
        "echo '' && xcodebuild -version",
        "docker \\\nrun app",
        "sh -c 'eval eval eval eval lms load x'",
        "sudo --user root docker run alpine",
        "sudo --user=root docker run alpine",
        "sudo --group staff docker run alpine",
        "sudo --group=staff docker run alpine",
        "sudo --close-from 3 docker run alpine",
        "sudo --close-from=3 docker run alpine",
        "sudo --chdir /tmp docker run alpine",
        "sudo --chdir=/tmp docker run alpine",
        "sudo --host remote docker run alpine",
        "sudo --host=remote docker run alpine",
        "sudo --prompt Password: docker run alpine",
        "sudo --prompt=Password: docker run alpine",
        "sudo --chroot /alt docker run alpine",
        "sudo --chroot=/alt docker run alpine",
        "sudo --role sysadm docker run alpine",
        "sudo --role=sysadm docker run alpine",
        "sudo --type type_t docker run alpine",
        "sudo --type=type_t docker run alpine",
        "sudo --command-timeout 30 docker run alpine",
        "sudo --command-timeout=30 docker run alpine",
        "sudo --other-user bob docker run alpine",
        "sudo --other-user=bob docker run alpine",
        "sudo -R /alt docker run alpine",
        "sudo -R/alt docker run alpine",
        "sudo --user root --group staff docker run alpine",
        "env --unset FOO docker run alpine",
        "env -a x docker run alpine",
        "env --argv0 x docker run alpine",
        "env --argv0=x docker run alpine",
        "env --chdir /tmp docker run alpine",
        "stdbuf --input 0 docker run alpine",
        "stdbuf --output L docker run alpine",
        "stdbuf --output=L docker run alpine",
        "stdbuf --error 0 docker run alpine",
        "/usr/bin/time -o /tmp/t docker run alpine",
        "/usr/bin/time -al -o /tmp/t docker run alpine",
        "time --output /tmp/t --format %e docker run alpine",
        "time -p docker run alpine",
    ]
    .into_iter()
    .map(str::to_string)
    .collect::<Vec<_>>();
    commands.push("docker run ".to_string() + &"a ".repeat(4097));
    commands.push("echo ".to_string() + &"a".repeat(65536));
    for _ in 0..count {
        let prefix = rng.choice(&[
            "env -i ",
            "sudo -u me ",
            "command -- ",
            "",
            "time ",
            "sh -c '",
            "xargs -n 3 ",
        ]);
        let cmd = rng.choice(&[
            "docker compose run",
            "docker run",
            "codex review",
            "npm run build",
            "xcrun simctl boot",
            "lms load",
            "echo",
            "xcodebuild",
            "ollama run",
            "mlx_lm.server",
        ]);
        commands.push(format!(
            "{prefix}{cmd} {}{}",
            soup(&mut rng, 6),
            rng.choice(&["", "'", " ; docker start app", "\n", " && lms load test"])
        ));
    }
    commands.extend(
        [
            "sudo --user root docker run alpine",
            "timeout --signal TERM 10 docker run alpine",
            "timeout --kill-after 5 10 docker run alpine",
            "gtimeout --signal TERM 10 docker run alpine",
            "gtimeout --kill-after 5 10 docker run alpine",
            "nice --adjustment 10 docker run alpine",
            "sudo --user",
            "nice --adjustment",
            "timeout --signal",
            "gtimeout --kill-after",
            "sudo --user=x docker run alpine",
            "sudo --user root -- docker run alpine",
            "sudo -- --user root docker run alpine",
            "sudo --user x --user root docker run alpine",
            "timeout --signal TERM --kill-after 5 10 docker run alpine",
        ]
        .map(String::from),
    );
    let groups = consumers::group_rows(
        &probes::parse_ps("1 200 /CoreSimulator/App\n2 100 /codex"),
        3,
    );
    for cmd in commands {
        let shell = outcome(hooks::simple_commands(&cmd), |cmds| {
            Value::Array(vec![
                Value::string(hooks::shell_text(&cmd)),
                Value::Bool(hooks::may_be_guarded(&cmd)),
                Value::Array(cmds.into_iter().map(strings).collect()),
            ])
        });
        cases.add("shell", vec![Value::string(&cmd)], shell);
        let payload = Value::object(vec![
            ("tool_name", Value::string("Bash")),
            (
                "tool_input",
                Value::object(vec![("command", Value::string(cmd))]),
            ),
        ]);
        let state = parse(rng.choice(&[
            "{}",
            r#"{"pressure":4}"#,
            r#"{"pressure":2}"#,
            r#"{"pressure":1,"availablePercent":90,"ramBytes":34359738368}"#,
        ]));
        hook_case(&mut cases, payload, &state, &groups);
    }
    for payload in [
        "null",
        "{}",
        r#"{"tool_name":"Bash","tool_input":{"command":"cat <<'\ud800'\n\ufffd\nnpm ci\n\ud800\n"}}"#,
        r#"{"tool_name":"Bash","tool_input":{"command":"cat <<'\ufffd'\n\ufffd\nnpm ci\n\ufffd\n"}}"#,
        r#"{"tool_name":"Bash","tool_input":{"command":"cat <<-'\udfff'\n\t\ud800\n\udb80\udc00\nnpm ci\n\udfff\n"}}"#,
        r#"{"tool_name":"Agent"}"#,
        r#"{"tool_name":"Workflow"}"#,
        r#"{"tool_name":"mcp__Claude_Code_iOS_Simulator__control","tool_input":{"action":"launch"}}"#,
        r#"{"tool_name":"mcp__Claude_Code_iOS_Simulator__build"}"#,
    ] {
        hook_case(&mut cases, parse(payload), &Value::Null, &[]);
    }
    cases.compare();
}

// mem_guard.py: def _descendants(tree, root, limit=_MEMBERS_MAX - 1)
fn pids(values: impl IntoIterator<Item = i128>) -> Value {
    Value::Array(values.into_iter().map(Value::integer).collect())
}

#[test]
// mem_guard.py: def _identities_ps(self, wanted)
fn process_snapshots_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    for pid in [
        "true",
        "null",
        "1",
        "2",
        "2.0",
        "2147483647",
        "2147483648",
        "-42",
    ] {
        let v = parse(pid);
        cases.add(
            "pid",
            vec![v.clone()],
            outcome(
                registry::valid_pid(&v).map_err(|e| e.code()),
                Value::integer,
            ),
        );
    }
    for stamp in [
        "",
        "wrong",
        "Thu Jan 1 00:00:00 1970",
        "Wed Jan  1 0:00:00 1970",
        "Sat Feb 29 14:33:15 2020",
        "Sun Feb 30 25:00:00 2024",
        "Fri Mar 1 00:00:00 1900",
        "Tue Nov 30 20:00:00 0000",
    ] {
        for recorded in [stamp, "Thu Jan 1 00:00:00 1970", "Thu Mar 1 00:00:00 1900"] {
            let before = Value::string(recorded);
            let now = Value::string(stamp);
            cases.add(
                "start",
                vec![before.clone(), now.clone()],
                Value::Array(vec![
                    integer(registry::start_epoch(stamp)),
                    Value::Bool(registry::same_start(&before, &now, 0)),
                ]),
            );
        }
    }
    for text in [
        "",
        "42 1 0\nbad\n88 42 501\n99 88 501\n90 42 502\n89 42 501",
        "42 50 501\n50 99 501\n99 42 501\ninvalid\n99 42 777",
        "４２ １ ０\n１ １ ０\n９９ ４２ ７",
    ] {
        for (root, limit) in [(42, 0), (42, 1), (42, 512), (50, 3), (99, 1)] {
            let answer = registry::tree(text, 42).map_or(Value::Null, |tree| {
                let rows = tree
                    .iter()
                    .map(|(&pid, &(parent, uid))| {
                        Value::Array(vec![Value::integer(pid), pids([parent, uid])])
                    })
                    .collect();
                Value::Array(vec![
                    Value::Array(rows),
                    pids(registry::protected(&tree, 42, None)),
                    Value::Bool(registry::descends_from(&tree, 99, root)),
                    pids(registry::descendants(&tree, root, limit)),
                ])
            });
            cases.add(
                "tree",
                vec![
                    Value::string(text),
                    Value::integer(root),
                    Value::integer(limit as i128),
                ],
                answer,
            );
        }
    }
    for text in ["bad", "42 21 501 Mon Jan  3 14:33:00 2022 /dir/a File\n99 1 0 Thu Jan 1 00:00:00 1970", " 42 1 0 Foo Bar 32 7:99:00 1234 /tmp/\n42 3 2 Mon Jan 1 00:00:00 1999 /a/b\n42 1 2 Mon Jan 3 0:0:0 2022 /oops"] {
        for (rc,err) in [(0,""),(1,"  "),(1,"refused"),(2,"")] {
            let answer = registry::identities_ps(&[42,99],text,err,rc).map_or(Value::Null,|rows|Value::Array(rows.into_iter().map(|(pid,row)|Value::Array(vec![Value::integer(pid),row])).collect()));
            cases.add("identities",vec![Value::string(text),Value::string(err),Value::integer(rc.into())],answer);
        }
    }
    cases.compare();
}

#[test]
// mem_guard.py: def _read_paused(self)
fn registry_validation_and_recovery_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    let entry = parse(
        r#"{"schemaVersion":1,"pid":99,"label":"  task\tA","startTime":"old","comm":"cmd","registeredAt":1,"noRepauseUntil":13.25}"#,
    );
    for (key, value) in [
        ("schemaVersion", "true"),
        ("schemaVersion", "2"),
        ("comm", "null"),
        ("pid", "true"),
        ("pid", "99"),
        ("startTime", r#""""#),
        ("label", "42"),
        ("noRepauseUntil", "NaN"),
        ("registeredAt", "false"),
    ] {
        let mut obj = entry.clone();
        obj.set(key, parse(value));
        cases.add(
            "entry",
            vec![obj.clone()],
            Value::Array(vec![
                registry::valid_entry(&obj).unwrap().unwrap_or(Value::Null),
                registry::valid_member(&obj).unwrap_or(Value::Null),
            ]),
        );
    }
    let mut job = entry.clone();
    job.set("pausedAt", Value::integer(5));
    job.set(
        "members",
        Value::Array(vec![
            entry.clone(),
            Value::Null,
            parse(r#"{"pid":7,"startTime":"t","comm":null}"#),
        ]),
    );
    job.set("pauser", parse(r#"{"pid":88,"startTime":"old"}"#));
    let mut second = job.clone();
    second.set("pid", Value::integer(55));
    second.set("resumeBy", Value::Float(6.0));
    second.set("pauser", parse(r#"{"pid":42,"startTime":"other"}"#));
    let data = Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        (
            "jobs",
            Value::Array(vec![entry.clone(), job, Value::Null, second]),
        ),
    ]);
    let jobs = registry::read_paused(&data).unwrap();
    for now in [5.0, 6.0, 1205.0] {
        for ids in [
            "null",
            "{}",
            r#"{"88":{"startTime":"old"}}"#,
            r#"{"88":{"startTime":"new"}}"#,
        ] {
            let obj = parse(ids);
            let identities = match &obj {
                Value::Object(rows) => Some(
                    rows.iter()
                        .map(|(k, v)| (k.as_str().unwrap().parse().expect("pid"), v.clone()))
                        .collect(),
                ),
                _ => None,
            };
            let due = registry::resume_overdue(&jobs, now, 42, identities.as_ref(), 0);
            cases.add(
                "paused",
                vec![data.clone(), Value::Float(now), obj],
                Value::Array(vec![
                    Value::Array(jobs.clone()),
                    Value::Array(registry::paused(&jobs)),
                    pids(due),
                ]),
            );
        }
    }
    let tree = registry::Tree::from([(99, (50, 501))]);
    for (uid, start, comm, parent) in [
        (501, "old", "cmd", 50),
        (502, "old", "cmd", 50),
        (501, "new", "cmd", 50),
        (501, "old", "other", 50),
        (501, "old", "cmd", 51),
    ] {
        let identity = Value::object(vec![
            ("uid", Value::integer(uid)),
            ("startTime", Value::string(start)),
            ("comm", Value::string(comm)),
            ("ppid", Value::integer(parent)),
        ]);
        for (root, closing) in [(50, false), (99, false), (50, true)] {
            for current in [Some(&identity), None] {
                let ids = current.map(|v| std::collections::BTreeMap::from([(99, v.clone())]));
                let listed =
                    registry::list_pausable(std::slice::from_ref(&entry), ids.as_ref(), 501, 0);
                let stop = registry::can_stop_member(&entry, current, root, &tree, 501, closing, 0);
                let resume = registry::can_resume_member(&entry, current, 501, 0);
                cases.add(
                    "identity",
                    vec![
                        entry.clone(),
                        current.cloned().unwrap_or(Value::Null),
                        Value::integer(root),
                        Value::Bool(closing),
                    ],
                    Value::Array(vec![
                        Value::Array(listed),
                        Value::Bool(stop),
                        Value::Bool(resume),
                    ]),
                );
            }
        }
    }
    for (count, len) in [(255, 10), (256, 0), (0, 44000), (0, 40000)] {
        let record = vec![entry.clone(); count];
        let job = Value::object(vec![("label", Value::string("é".repeat(len)))]);
        let fit = registry::recovery_fits(&record, &job).expect("finite");
        cases.add("fits", vec![Value::Array(record), job], Value::Bool(fit));
    }
    cases.compare();
}

#[test]
// mem_guard.py: def register(self, pid, label)
fn registration_refusals_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    let label = Value::string("  background\n task ");
    let tree = registry::Tree::from([
        (42, (50, 501)),
        (50, (10, 501)),
        (10, (1, 501)),
        (99, (50, 501)),
        (80, (1, 501)),
    ]);
    let snapshot = Value::Object(
        tree.iter()
            .map(|(k, &(p, u))| (k.to_string().into(), pids([p, u])))
            .collect(),
    );
    for pid in [1, 10, 42, 50, 80, 99, 100] {
        for text in [
            "null",
            r#"{"uid":502,"comm":"task","path":"/bin/task","startTime":"x"}"#,
            r#"{"uid":501,"comm":"task","path":"/bin/task","startTime":"x"}"#,
            r#"{"uid":501,"comm":"task","path":"/A.app/Contents/MacOS/task","startTime":"x"}"#,
        ] {
            let v = Value::integer(pid);
            let identity = parse(text);
            let entry = registry::registration(
                &v,
                &label,
                Some(&tree),
                42,
                501,
                identity.truthy().then_some(&identity),
                1.2345,
            );
            cases.add(
                "register",
                vec![v, label.clone(), snapshot.clone(), identity],
                outcome(entry.map_err(|e| e.code()), |v| v),
            );
        }
    }
    cases.compare();
}

#[test]
// mem_guard.py: def _cmd_hook(ctx)
fn hook_input_validation_matches_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    for input in [
        "",
        "null",
        "[]",
        r#"{"tool_name":""}"#,
        r#"{"tool_name":"Read"}"#,
        r#"{"tool_name":"Bash","tool_input":{"command":" \t"}}"#,
        r#"{"tool_name":"Bash","tool_input":{"command":"docker run app"}}"#,
        r#"{"tool_name":"Bash","tool_input":{"command":"docker 'bad"}}"#,
    ] {
        let status = guard::hook_payload(input.as_bytes())
            .and_then(|p| hooks::hook_match(&p))
            .map_or(2, |_| 0);
        cases.add(
            "cmd_hook",
            vec![Value::string(input)],
            Value::integer(status),
        );
    }
    assert_eq!(guard::hook_payload(&[255]), Err("UNICODEDECODEERROR"));
    assert_eq!(
        guard::hook_payload(&vec![b' '; guard::HOOK_MAX + 1]),
        Err("VALUEERROR")
    );
    cases.compare();
}

#[test]
// mem_guard.py: def tick(self, state=None)
fn watchdog_hysteresis_and_notifications_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    let jobs = [
        parse(
            r#"{"pid":55,"label":"worker","startTime":"a","members":[{},{}],"pausedAt":10.0,"failed":[56]}"#,
        ),
        parse(r#"{"pid":65,"label":"worker 2","startTime":"b","members":[{}],"pausedAt":15.0}"#),
    ];
    let samples = [
        parse("{}"),
        parse(r#"{"pressure":1}"#),
        parse(
            r#"{"pressure":2,"consumers":[{"group":"ios-simulator","residentBytes":123,"label":"Phone"}]}"#,
        ),
        parse(r#"{"availablePercent":25}"#),
        parse(
            r#"{"pressure":4,"availablePercent":2,"compressedBytes":90,"ramBytes":100,"swapUsedBytes":60,"vmFreeBytes":0,"suggestions":["test tip"]}"#,
        ),
    ];
    for cfg in [
        parse("{}"),
        parse(
            r#"{"pause_after_seconds":5,"resume_after_seconds":10,"max_pause_seconds":60,"notify_cooldown_seconds":20,"notifications":false}"#,
        ),
    ] {
        let mut watch = Watchdog::new(Some(&cfg));
        let mut ticks = Vec::new();
        let mut answers = Vec::new();
        for (now, index, entries, len) in [
            (0, 0, false, 0),
            (1, 2, false, 0),
            (2, 4, true, 0),
            (4, 3, true, 0),
            (5, 4, true, 0),
            (14, 4, false, 0),
            (15, 4, true, 2),
            (16, 4, true, 2),
            (20, 4, true, 2),
            (70, 4, false, 2),
            (71, 4, false, 2),
            (75, 4, false, 2),
            (76, 1, false, 2),
            (77, 2, false, 2),
            (80, 3, false, 2),
            (90, 3, false, 2),
            (91, 1, false, 2),
            (110, 1, false, 2),
            (120, 0, false, 0),
            (1300, 4, true, 2),
            (1301, 1, false, 0),
            (1302, 4, true, 2),
            (1305, 4, true, 2),
            (1315, 4, true, 2),
        ] {
            let now = f64::from(now);
            let state = &samples[index];
            let paused = &jobs[..len];
            let mut events = watch.tick(now, state);
            let mut calls = Vec::new();
            if watch.level == Some("critical")
                && watch.pause_due(now, || {
                    calls.push(Value::string("entries"));
                    entries
                })
            {
                calls.push(Value::string("pause"));
                events.extend(watch.pause_event(&paused[..len.min(1)]));
            }
            if let Some(cause) = watch.resume_due(now, paused) {
                let resumed = match &cause {
                    Resume::Recovered => {
                        calls.push(Value::Null);
                        paused.to_vec()
                    }
                    Resume::Limit(overdue) => {
                        calls.push(pids(overdue.iter().copied()));
                        paused
                            .iter()
                            .filter(|job| {
                                overdue.contains(
                                    &registry::valid_pid(job.get("pid").expect("pid"))
                                        .expect("numeric"),
                                )
                            })
                            .cloned()
                            .collect()
                    }
                };
                events.extend(watch.resume_events(&cause, paused, &resumed));
            }
            let exempt = watch
                .exempt
                .iter()
                .map(|(pid, start)| Value::Array(vec![Value::integer(*pid), Value::string(start)]))
                .collect();
            ticks.push(Value::Array(vec![
                Value::Float(now),
                state.clone(),
                Value::Bool(entries),
                Value::Array(paused.to_vec()),
            ]));
            answers.push(Value::Array(vec![
                Value::Array(events),
                Value::Array(calls),
                Value::Array(exempt),
            ]));
        }
        cases.add(
            "watch",
            vec![cfg, Value::Array(ticks)],
            Value::Array(answers),
        );
    }
    cases.compare();
}

#[test]
// mem_guard_common.py: def _read_small_json(path, limit, uid, *, dir_fd=None, inode=None)
fn private_record_bounds_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    for regular in [false, true] {
        for owner in [6, 7] {
            for mode in [0o700, 0o750, 0o1700] {
                cases.add(
                    "private",
                    vec![
                        Value::Bool(regular),
                        Value::integer(owner.into()),
                        Value::integer(mode.into()),
                    ],
                    outcome(
                        common::private_dir_mode(regular, owner, 7, mode),
                        |output| integer(output.map(i128::from)),
                    ),
                );
            }
            for size in [policy::CONFIG_MAX, policy::CONFIG_MAX + 1] {
                cases.add(
                    "metadata",
                    vec![
                        Value::Bool(regular),
                        Value::integer(owner.into()),
                        Value::integer(size as i128),
                    ],
                    policy::config_from_record(
                        &parse(r#"{"floor_gib":5}"#),
                        regular,
                        owner,
                        7,
                        size,
                    )
                    .unwrap(),
                );
            }
            for text in ["[1]", r#"{"a":"😀"}"#, "{}", "{bad", "true"] {
                for limit in [text.len() - 1, text.len()] {
                    cases.add(
                        "small",
                        vec![
                            Value::string(text),
                            Value::Bool(regular),
                            Value::integer(owner.into()),
                            Value::integer(limit as i128),
                        ],
                        common::read_small_json(text.as_bytes(), limit, regular, owner, 7)
                            .unwrap_or(Value::Null),
                    );
                }
            }
        }
    }
    for event in [Value::Null, parse(r#"{"bad":NaN}"#)] {
        let line = events::journal_line(&event, 10.0);
        cases.add(
            "journal",
            vec![event, Value::Float(10.0), Value::integer(20)],
            outcome(line, Value::string),
        );
    }
    cases.compare();
}

#[test]
// mem_guard.py: def _status_text(block)
fn status_text_preserves_codepoints() {
    let block = parse(
        r#"{"level":"w\ud800","availablePercent":"x\udcff","reasons":[],"consumers":[],"paused":[],"suggestions":[]}"#,
    );
    let mut cases = Cases::default();
    cases.add(
        "status_text",
        vec![block.clone()],
        Value::String(guard::status_text(&block)),
    );
    cases.compare();
}

#[test]
// mem_guard.py: def hook_match(payload)
fn shipped_matcher_keeps_known_bypasses_guarded() {
    python_version::require_python();
    let mut cases = Cases::default();
    let state = parse(r#"{"level":"normal"}"#);
    let commands = [
        (
            r#"{"tool_name":"Bash","tool_input":{"command":"echo '>' ; npm ci"}}"#,
            "echo '>' ; npm ci",
        ),
        (
            r#"{"tool_name":"Bash","tool_input":{"command":"echo '>' | npm ci"}}"#,
            "echo '>' | npm ci",
        ),
        (
            r#"{"tool_name":"Bash","tool_input":{"command":"echo > `npm ci`"}}"#,
            "echo > `npm ci`",
        ),
        (
            r#"{"tool_name":"Bash","tool_input":{"command":"cat <<< `npm ci`"}}"#,
            "cat <<< `npm ci`",
        ),
        (
            r#"{"tool_name":"Bash","tool_input":{"command":"echo > >(npm ci)"}}"#,
            "echo > >(npm ci)",
        ),
        (
            r#"{"tool_name":"Bash","tool_input":{"command":"<<<text npm ci"}}"#,
            "<<<text npm ci",
        ),
        (
            r#"{"tool_name":"Bash","tool_input":{"command":"A=1 <<<text command npm ci"}}"#,
            "A=1 <<<text command npm ci",
        ),
        (
            r#"{"tool_name":"Bash","tool_input":{"command":"nice -n 1 <<<text npm ci"}}"#,
            "nice -n 1 <<<text npm ci",
        ),
        (
            r#"{"tool_name":"Bash","tool_input":{"command":"<<< text npm ci"}}"#,
            "<<< text npm ci",
        ),
        (
            r#"{"tool_name":"Bash","tool_input":{"command":"A=1 <<< text command npm ci"}}"#,
            "A=1 <<< text command npm ci",
        ),
        (
            r#"{"tool_name":"Bash","tool_input":{"command":"nice -n 1 <<< text npm ci"}}"#,
            "nice -n 1 <<< text npm ci",
        ),
        (
            r#"{"tool_name":"Bash","tool_input":{"command":"<<<\ttext npm ci"}}"#,
            "<<<\ttext npm ci",
        ),
        (
            r#"{"tool_name":"Bash","tool_input":{"command":"A=1 <<<\ttext command npm ci"}}"#,
            "A=1 <<<\ttext command npm ci",
        ),
        (
            r#"{"tool_name":"Bash","tool_input":{"command":"nice -n 1 <<<\ttext npm ci"}}"#,
            "nice -n 1 <<<\ttext npm ci",
        ),
        (
            r#"{"tool_name":"Bash","tool_input":{"command":"0<<<'two words' npm ci"}}"#,
            "0<<<'two words' npm ci",
        ),
        (
            r#"{"tool_name":"Bash","tool_input":{"command":"A=1 0<<<'two words' command npm ci"}}"#,
            "A=1 0<<<'two words' command npm ci",
        ),
        (
            r#"{"tool_name":"Bash","tool_input":{"command":"nice -n 1 0<<<'two words' npm ci"}}"#,
            "nice -n 1 0<<<'two words' npm ci",
        ),
        (
            r#"{"tool_name":"Bash","tool_input":{"command":"0<<< 'two words' npm ci"}}"#,
            "0<<< 'two words' npm ci",
        ),
        (
            r#"{"tool_name":"Bash","tool_input":{"command":"A=1 0<<< 'two words' command npm ci"}}"#,
            "A=1 0<<< 'two words' command npm ci",
        ),
        (
            r#"{"tool_name":"Bash","tool_input":{"command":"nice -n 1 0<<< 'two words' npm ci"}}"#,
            "nice -n 1 0<<< 'two words' npm ci",
        ),
        (
            r#"{"tool_name":"Bash","tool_input":{"command":"0<<<\t'two words' npm ci"}}"#,
            "0<<<\t'two words' npm ci",
        ),
        (
            r#"{"tool_name":"Bash","tool_input":{"command":"A=1 0<<<\t'two words' command npm ci"}}"#,
            "A=1 0<<<\t'two words' command npm ci",
        ),
        (
            r#"{"tool_name":"Bash","tool_input":{"command":"nice -n 1 0<<<\t'two words' npm ci"}}"#,
            "nice -n 1 0<<<\t'two words' npm ci",
        ),
        (
            r#"{"tool_name":"Bash","tool_input":{"command":"echo <<< \"$(printf hi)\" `npm ci`"}}"#,
            "echo <<< \"$(printf hi)\" `npm ci`",
        ),
    ];
    for (payload_json, command) in commands {
        let payload = parse(payload_json);
        assert_eq!(
            hooks::hook_match(&payload),
            Ok(Some(("npm ci".into(), "build"))),
            "{command}",
        );
        hook_case(&mut cases, payload, &state, &[]);
    }
    cases.compare();
}

#[test]
#[ignore = "needs AGIW_HOOK_CORPUS: run with --ignored"]
// mem_guard.py: def hook_match(payload)
fn hook_corpus_matches_python() {
    let path = match std::env::var("AGIW_HOOK_CORPUS") {
        Ok(path) => path,
        Err(std::env::VarError::NotPresent) => panic!("AGIW_HOOK_CORPUS is unset"),
        Err(error) => panic!("AGIW_HOOK_CORPUS: {error}"),
    };
    python_version::require_python();
    let text = std::fs::read_to_string(path).expect("AGIW_HOOK_CORPUS");
    let parsed = parse(text.as_str());
    let Value::Array(commands) = &parsed else {
        panic!("AGIW_HOOK_CORPUS must be a JSON array");
    };
    let mut cases = Cases::default();
    let state = parse(r#"{"level":"normal"}"#);
    for command in commands.iter() {
        let Value::String(command) = command else {
            panic!("AGIW_HOOK_CORPUS entry must be a string");
        };
        let payload = Value::object(vec![
            ("tool_name", Value::string("Bash")),
            (
                "tool_input",
                Value::object(vec![("command", Value::String(command.clone()))]),
            ),
        ]);
        hook_case(&mut cases, payload, &state, &[]);
    }
    cases.compare();
}

#[test]
fn existing_matches_regression() {
    for command in [
        "npm ci",
        "env -u FOO npm ci",
        "env -S ignored npm ci",
        "env --split-string ignored npm ci",
        "cat <<< text npm ci",
        "<<< 'two words' npm ci",
        "nice -n 1 0<<<text npm ci",
        "echo > `npm ci`",
        "echo > >(npm ci)",
        "echo '>' ; npm ci",
        "> npm ci",
        "cat <<EOF\nbody\nEOF\nnpm ci",
        "bash -c 'npm ci'",
        "npm ci > build.log",
    ] {
        assert_eq!(
            hooks::match_command(command, 0),
            Ok(Some(("npm ci".into(), "build"))),
            "{command}"
        );
    }
}

#[test]
fn strongest_match_survives_both_parses() {
    for command in [
        "env -S ignored lms load model",
        "lms load model > out npm ci",
        "env -S \"'\" lms load model",
        "npm ci; env -S 'lms load model'",
        r"env -S 'lms load \_--help'",
        r"env -S 'lms load\_model'",
        r"npm ci; env -S 'lms\_load\_model'",
        "npm ci; cat <<EOF\n$(lms load model)\nEOF",
    ] {
        assert_eq!(
            hooks::match_command(command, 0),
            Ok(Some(("lms load".into(), "model"))),
            "{command}"
        );
    }
}

#[test]
fn a_quoted_or_escaped_split_flag_does_not_hide_the_command() {
    for command in [
        r"env -\S 'npm ci'",
        r#"env -"S" 'npm ci'"#,
        "env -'S' 'npm ci'",
        r"env --split\-string=npm\ ci",
    ] {
        assert_eq!(
            hooks::match_command(command, 0),
            Ok(Some(("npm ci".into(), "build"))),
            "{command}"
        );
    }
}

#[test]
fn short_flags_written_together_do_not_hide_the_command() {
    for command in [
        "env -iS 'npm ci'",
        "env -vS 'npm ci'",
        "env -iS'npm ci'",
        "env -ivS 'npm ci'",
        "env -iu HOME npm ci",
        "env -iC /tmp npm ci",
        "sudo -Eu someone npm ci",
    ] {
        assert_eq!(
            hooks::match_command(command, 0),
            Ok(Some(("npm ci".into(), "build"))),
            "{command}"
        );
    }
}

#[test]
fn split_string_regression() {
    for command in [
        r#"env -S '"npm\_ci"'"#,
        "echo '$(npm ci)'",
        r#"echo "\$(npm ci)""#,
    ] {
        assert_eq!(hooks::match_command(command, 0), Ok(None), "{command}");
    }
    for command in [
        "env --split-string npm ci",
        "env -S npm ci",
        "env -S 'npm ci'",
        "env --split-string='npm ci'",
        "env -Snpm ci",
        r"env -S 'npm\_ci'",
        r"env -S 'npm\_ci'; echo `docker run --bad`",
        r"env -S 'npm ci\cignored'",
        "env -S 'npm ci # --help'",
        r#"env -S 'sh -c "npm\_ci"'"#,
        r#"echo "$(npm ci)""#,
        "env -u X -S 'npm' ci",
    ] {
        assert_eq!(
            hooks::match_command(command, 0),
            Ok(Some(("npm ci".into(), "build"))),
            "{command}"
        );
    }
}

#[test]
fn heredoc_expansion_regression() {
    for delimiter in ["'EOF'", "\"EOF\"", "\\EOF", "E'OF'"] {
        let command = format!("cat <<{delimiter}\n$(npm ci)\nEOF");
        assert_eq!(hooks::match_command(&command, 0), Ok(None));
    }
    assert_eq!(
        hooks::match_command("cat <<EOF\n\\$(npm ci)\nEOF", 0),
        Ok(None)
    );
    assert_eq!(
        hooks::match_command("cat <<EOF\n$(npm ci)\nEOF", 0),
        Ok(Some(("npm ci".into(), "build")))
    );
}

#[test]
fn here_string_newline_regression() {
    assert_eq!(
        hooks::match_command("cat <<< foo\nnpm ci", 0),
        Ok(Some(("npm ci".into(), "build")))
    );
}

#[test]
fn leading_redirection_regression() {
    for command in [
        "> out npm ci",
        "2>> 'build log' npm ci",
        "< in > out npm ci",
    ] {
        assert_eq!(
            hooks::match_command(command, 0),
            Ok(Some(("npm ci".into(), "build"))),
            "{command}"
        );
    }
}

#[test]
fn here_string_substitution_regression() {
    assert_eq!(hooks::match_command("cat <<< '$(npm ci)'", 0), Ok(None));
    assert_eq!(
        hooks::match_command("cat <<< \"$(npm ci)\"", 0),
        Ok(Some(("npm ci".into(), "build")))
    );
}

#[test]
fn reading_backtick_substitutions() {
    for command in [
        "echo `npm ci`",
        r#"echo "`npm ci`""#,
        r"echo `echo \`npm ci\``",
        r#"echo "`echo \`npm ci\``""#,
        r#"echo "$(echo `npm ci`)""#,
        "echo `npm ci` `unfinished",
        "echo $(echo `npm ci`)",
        "echo `echo $(npm ci)`",
        "cat <<EOF\n`npm ci`\nEOF",
    ] {
        assert_eq!(
            hooks::match_command(command, 0),
            Ok(Some(("npm ci".into(), "build"))),
            "{command}"
        );
    }
    for command in [
        "echo '`npm ci`'",
        r"echo \`npm ci\`",
        "echo `npm ci",
        r"echo `echo '\`npm ci\`'`",
        "cat <<'EOF'\n`npm ci`\nEOF",
    ] {
        assert_eq!(hooks::match_command(command, 0), Ok(None), "{command}");
    }
    assert_eq!(
        hooks::match_command("npm ci; echo `lms load m`", 0),
        Ok(Some(("lms load".into(), "model")))
    );
    assert_eq!(
        hooks::match_command("npm ci; echo `unfinished", 0),
        Ok(Some(("npm ci".into(), "build")))
    );
}

#[test]
fn printed_command_substitutions() {
    for (command, label, category) in [
        ("bash -c '$(echo npm ci)'", "npm ci", "build"),
        ("bash -c \"$(echo npm ci)\"", "npm ci", "build"),
        ("eval \"$(echo npm ci)\"", "npm ci", "build"),
        ("bash -c 'eval \"$(echo npm ci)\"'", "npm ci", "build"),
        ("`echo npm ci`", "npm ci", "build"),
        ("$(echo 'lms load m')", "lms load", "model"),
        ("`printf '%s %s' ollama 'run x'`", "ollama run", "model"),
        (r"true && $(printf 'npm ci\n')", "npm ci", "build"),
        ("$(echo npm) ci", "npm ci", "build"),
    ] {
        assert_eq!(
            hooks::match_command(command, 0),
            Ok(Some((label.into(), category))),
            "{command}"
        );
    }
    for command in [
        "echo hello",
        "echo npm ci",
        "printf '%s\\n' hello",
        "bash -c 'echo $(echo npm ci)'",
        r#"git commit -m "$(echo npm ci)""#,
        "echo `echo npm ci`",
        "echo $(printf 'npm ci')",
        "'$(echo npm ci)'",
        "$(echo $cmd ci)",
    ] {
        assert_eq!(hooks::match_command(command, 0), Ok(None), "{command}");
    }
}
