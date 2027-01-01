mod checkout_bin;
pub mod l18;
mod recursion;

use agiw_orchestrator_mcp::{
    eci_fast_check::values::{array, at, count, get, pairs, s, text},
    free_pool_call as f,
    https_curl::Curl,
    json::{
        self, Value as Json,
        Value::{Array, Bool, Float, Null},
    },
    python_str::fsdecode,
    urandom,
};
use l18::{oracle, Temp};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::{fs, path::Path, time::Duration};

const SCRIPT: &str = include_str!("free_pool_call.pyfragment");
const DAY: &str = "2024-01-01";
const NOW: f::UnixNanos = 1_704_067_200_123_456_000;
const CONFIG: &str = r#"{
"version":"fixture",
"groups":{
  "official_1M":{"fleet_ceiling":8000,"legacy_names":["large"]},
  "official_10M":{"fleet_ceiling":25000},
  "extra":{"fleet_ceiling":5000,"counts_toward":"official_1M","block_if_billed_today":true}
},
"fleet":{"split":{"fixture":0.8}},
"models":{
 "a":{"group":"official_1M","enabled":true,"listed_id":"a","listed_snapshots":["a-2024-01-01"],"request_id":"alias","reasoning_effort":"low","code_trusted":true},
 "b":{"group":"official_10M","enabled":true,"listed_id":"b-2024-01-01","max_total_tokens":10000,"max_output_tokens":2000,"price_usd_per_1m":[2.3,7.7]},
 "c":{"group":"extra","enabled":true,"listed_id":"listed-2024-01-01","requires_hard":true},
 "d":{"group":"official_1M","enabled":false},
 "e":{"group":"official_10M","enabled":true,"verified_machines":[]},
 "f":{"group":"extra","doc_status":"retired","enabled":true},
 "g":{"group":"official_1M","listed_id":"unsupported-pro","enabled":true}
},
"doc_status_blocked":["retired"],
"routes":{"docs":["a","b"],"code":["b","a"],"hard":["d","c","a"],"local":[],"blocked":["d","e","f","g"]},
"code_kinds":["code"],
"legacy_model_fallback":{"a":["b"]},
"hard_blocks":{"substrings":["-pro"],"prefixes":["deprecated"]},
"limits":{"default_max_output":500,"run_cost_cap_usd":0.25}
}"#;
const MACHINE: &str = r#"{"machine_id":"fixture","receipts_dir":".","extra_ledgers":["legacy","legacy"],"openai_project":"test","openai_org":"test-org"}"#;

// free_pool_call.py: def load_routing(path=None)
fn parse(t: &str) -> Json {
    let json::Parsed::Value(v) = json::loads(t, json::LOADS) else {
        panic!("fixture")
    };
    v
}

// free_pool_call.py: def _write(obj)
fn strings(v: &[&str]) -> Json {
    Array(v.iter().map(s).collect())
}

// free_pool_call.py: def _write(obj)
fn int(v: i128) -> Json {
    Json::integer(v)
}

// free_pool_call.py: def main(argv=None)
fn result(value: f::Outcome<Json>) -> Json {
    let inner = match value {
        Ok(v) => Array(vec![s("ok"), v]),
        Err(e) if e.class == "REFUSED" => Array(vec![
            s(e.class),
            s(&e.message),
            s(e.code),
            int(e.exit_code.into()),
            e.detail,
        ]),
        Err(e) => Array(vec![s(e.class), s(&e.message)]),
    };
    Array(vec![inner, s(""), s("")])
}

// free_pool_call.py: def main(argv=None)
fn ok(v: Json) -> Json {
    result(Ok(v))
}

// free_pool_call.py: def main(argv=None)
fn done(x: f::Outcome<()>) -> Json {
    result(x.map(|_| Null))
}

// free_pool_call.py: def main(argv=None)
fn stream(exit: f::Exit, returned: bool) -> Json {
    let inner = if returned {
        Array(vec![s("ok"), int(exit.code.into())])
    } else {
        Array(vec![
            s("SYSTEMEXIT"),
            s(exit.code.to_string()),
            int(exit.code.into()),
        ])
    };
    Array(vec![inner, s(&exit.stdout), s(&exit.stderr)])
}

// free_pool_call.py: def _write(obj)
fn written(t: String) -> Json {
    Array(vec![Array(vec![s("ok"), Null]), Json::string(t), s("")])
}

// free_pool_call.py: def plan(cfg, req, state)
fn route(v: f::Outcome<(json::PyStr, Json)>) -> Json {
    result(v.map(|(key, route)| Array(vec![s(&key), route])))
}

// free_pool_call.py: def plan(cfg, req, state)
fn optional(v: Option<json::PyStr>) -> Json {
    ok(v.map_or(Null, Json::string))
}

// free_pool_call.py: def plan(cfg, req, state)
fn logic(c: &Json) -> Json {
    let cfg = at(c, "cfg");
    let req = at(c, "req");
    let state = at(c, "state");
    let row = at(c, "row");
    let body = at(c, "body");
    let read = |name| text(at(c, name));
    let model = read("model");
    let key = read("key");
    let group = read("group");
    let t = read("t");
    let path = read("path");
    let meta = at(c, "meta");
    let (pass, report) = f::content_gate(path, t, meta);
    let (a, b) = f::request_caps(cfg, key).unwrap();
    let n = |v: &Json| {
        if let Json::Integer(t) = v {
            t.parse::<i128>().unwrap()
        } else {
            panic!("integer")
        }
    };
    let kind = match get(req, "kind") {
        Null => "",
        v => text(v),
    };
    Array(vec![
        ok(Bool(f::contains_secret(t))),
        done(f::check_name(path)),
        ok(Bool(f::is_log_line(t))),
        done(f::check_text(t)),
        ok(f::canon_project(t).map_or(Null, s)),
        done(f::gate(&[path], Some(t), meta)),
        ok(Array(vec![Bool(pass), report])),
        ok(s(f::model_base(model))),
        optional(f::hard_block_reason(cfg, model)),
        result(f::resolve_model(cfg, model).map(Json::string)),
        ok(s(f::classify_group(cfg, model))),
        ok(s(f::normalize_group(cfg, group))),
        ok(Array(vec![int(a), int(b)])),
        ok(s(f::utc_day(NOW))),
        result(f::row_day(row)),
        result(f::row_tokens(row).map(|v| Json::Integer(v.lexeme()))),
        ok(Array(f::pools(cfg, group).into_iter().map(s).collect())),
        result(f::estimate_input(t, cfg).map(int)),
        result(f::worst_cost(cfg, key, n(at(req, "est_in")), n(at(req, "max_out"))).map(Float)),
        result(
            f::candidates(cfg, kind, model)
                .map(|v| Array(v.into_iter().map(Json::string).collect())),
        ),
        optional(f::block_reason(cfg, key, req, state, DAY).unwrap()),
        optional(f::size_or_budget_reason(cfg, key, req, state).unwrap()),
        route(f::plan(cfg, req, state, DAY)),
        ok(Bool(f::credit_error(n(at(c, "status")) as u16, body))),
        ok(Json::String(f::output_text(body))),
        ok(Bool(f::served_ok(at(at(cfg, "models"), key), model))),
        f::check_model(cfg, model, at(state, "disabled"))
            .map_or_else(|| ok(Null), |e| stream(e, false)),
        ok(f::redirect_request().map_or(Null, |_| Bool(true))),
    ])
}

// free_pool_call.py: def _write(obj)
fn compare(cases: Vec<Json>, run: impl Fn(&Json) -> Json) {
    let expected = oracle(SCRIPT, &cases);
    for (index, (case, reply)) in cases.iter().zip(expected).enumerate() {
        let actual = run(case);
        for (pos, (rust, python)) in array(&actual).iter().zip(array(&reply)).enumerate() {
            assert_eq!(f::write(rust), f::write(python), "case {index} field {pos}");
        }
        assert_eq!(array(&actual).len(), array(&reply).len());
    }
}

#[test]
// free_pool_call.py: def plan(cfg, req, state)
fn gates_and_routing() {
    let (mut seed, count) = l18::fuzz();
    let texts = [
        "",
        "  ",
        "AGIW_Suite",
        "old -phone-os",
        " old \t PHONE OS ",
        "OPOS",
        "Jaryo",
        "NISI",
        "https://www.linear.app/x",
        "https://notion.site/",
        "HTTP://GRANOLA.AI",
        "http://notion.com_",
        "DEBUG\nINFO\nWarn\nERROR\nWARN",
        "Traceback (most recent call last):\n  File \"\n  File \"\n  File \"",
        "{\"ts\":0}",
        "ghp_x",
        "ghu_short",
        "ghp_XXXXXXXXXXXXXXXX",
        "lin_api_",
        "ntn_XXXXXXXXXXXXXXXXXXXX",
        "eyJXXXXXXXXXXXXXXXXXXXX.XXXXXXXXXXXXXXXXXXXX",
        "credential=XXXXXXXXXXXXXXXX",
        "xapp-",
        "https://foo.NOTİON.so?x",
        "süss",
        "😀",
        "1234567890",
        "2024-05-03 07:12",
        "[ERROR]",
        "<8>17 INFO",
        " \u{1c}\u{2000}",
        "oldphoneos",
    ];
    let paths = [
        "name",
        ".env.example",
        "auth.JSON ",
        ".ENV.local",
        "sub/secrets.txt",
        "x/y.log",
        "\\x\\a.log.gz",
        "id_rsa.pub",
        ".netrc",
        "abc.keychain-new",
        "a.Pem...",
        "lin_api_",
        "x.token",
        "x.log.txt",
        "test.rawlog",
        "",
    ];
    let models = [
        "a",
        "b",
        "c",
        "A-2024-01-01",
        "A-2024-07-01",
        "b-2024-01-01",
        "listed-2024-01-01",
        "A-٢٠٢٣-١٢-٣١",
        "deprecated-x",
        "abc-pro-x",
        "D",
        " F ",
        "missing",
        "a-٢٠٢٥-05-01",
        "e",
        "",
    ];
    let times = [
        "2024-01-02T00:45:10+0200",
        "2024-01-01T22:45:10-02:00",
        "2024-01-01",
        "bad",
        "2024-02-29 00:00:00",
        "2024-01-01T03:08:00.1Z",
        "20240101T235900-0230",
        "2024-01-02T00:45+02",
        "2024-01-01T00:45:00",
        "2023-02-29T00:00:00Z",
    ];
    let mut cases = Vec::new();
    for ix in 0..texts.len() + count {
        let mut rand = |n: usize| {
            if ix < texts.len() {
                ix % n
            } else {
                l18::next(&mut seed) as usize % n
            }
        };
        let mut cfg = parse(CONFIG);
        if rand(12) == 3 {
            let mut groups = at(&cfg, "groups").clone();
            groups.set(
                "official_1M",
                parse(r#"{"fleet_ceiling":3000,"disabled":true}"#),
            );
            cfg.set("groups", groups);
        } else if rand(12) == 5 {
            let mut groups = at(&cfg, "groups").clone();
            groups.set(
                "official_10M",
                parse(r#"{"fleet_ceiling":3000,"blocked_utc_days":["2024-01-01"]}"#),
            );
            cfg.set("groups", groups);
        }
        let model = models[rand(models.len())];
        let kind = ["", "docs", "hard", "local", "unknown", "code", "blocked"][rand(7)];
        let key = ["a", "b", "c", "d", "e", "f", "g"][rand(7)];
        let t = if ix < texts.len() {
            texts[ix].into()
        } else {
            format!("{}{}", texts[rand(texts.len())], texts[rand(texts.len())])
        };
        let group = ["large", "official_1M", "official_10M", "extra", "unknown"][rand(5)];
        let path = paths[rand(paths.len())];
        let meta = Json::object(vec![
            (
                "source",
                s(["code", " NoTIon ", "Granola", "spec", "Linear", ""][rand(6)]),
            ),
            ("kind", s(["security", "docs", ""][rand(3)])),
            ("project", s(&t)),
            ("security", Bool(rand(7) == 3)),
        ]);
        let req = Json::object(vec![
            ("model", s(model)),
            ("kind", if kind.is_empty() { Null } else { s(kind) }),
            ("hard", Bool(rand(2) > 0)),
            ("no_reroute", Bool(rand(4) == 2)),
            ("est_in", int(rand(3500) as i128)),
            ("max_out", int(1 + rand(1800) as i128)),
        ]);
        let state = Json::object(vec![
            ("machine_id", s("fixture")),
            (
                "used",
                Json::object(vec![("official_1M", int(rand(7500) as i128))]),
            ),
            (
                "billed",
                if rand(2) > 0 {
                    parse(r#"{"extra":["b"]}"#)
                } else {
                    Json::object(vec![])
                },
            ),
            (
                "disabled",
                if rand(4) == 0 {
                    parse(r#"{"a":{}}"#)
                } else {
                    Json::object(vec![])
                },
            ),
            ("share", Float(0.8)),
            ("spent_usd", Float(rand(4) as f64 / 10.0)),
        ]);
        let row = Json::object(vec![
            ("at", s(times[rand(times.len())])),
            ("tokens", Float(10.9)),
            (
                "total_tokens",
                [int(-3), Null, s("3"), int(9), Bool(true)][rand(5)].clone(),
            ),
        ]);
        let body = parse(
            [
                r#"{"error":{"message":"Insufficient CREDIT"}}"#,
                r#"{"error":{"type":"bad_billing"}}"#,
                r#"{"output":[null,{"content":[{"type":"output_text","text":"a"},{"type":"text","text":2},{"type":"binary","text":"other"}]}]}"#,
                "{}",
            ][rand(4)],
        );
        cases.push(Json::object(vec![
            ("op", s("logic")),
            ("cfg", cfg),
            ("req", req),
            ("state", state),
            ("row", row),
            ("body", body),
            ("model", s(model)),
            ("key", s(key)),
            ("group", s(group)),
            ("path", s(path)),
            ("t", s(&t)),
            ("meta", meta),
            ("status", int(if rand(3) == 0 { 402 } else { 400 })),
        ]));
    }
    compare(cases, logic)
}

struct Transport<'a> {
    c: &'a Json,
    trace: Vec<Json>,
}

impl f::Runtime for Transport<'_> {
    // free_pool_call.py: def utc_now()
    fn now(&self) -> f::UnixNanos {
        NOW
    }

    // free_pool_call.py: def _reserve(cfg, machine, req)
    fn pid(&self) -> u32 {
        42
    }

    // free_pool_call.py: def _free_pool_key(machine)
    fn credentials(&self, _: &Json) -> f::Credentials<'_> {
        f::Credentials {
            free_key: if at(self.c, "availability").truthy() {
                self.c.get("sample").map_or("fixture", text)
            } else {
                ""
            },
            ..Default::default()
        }
    }

    // free_pool_call.py: def post(machine, model_id, prompt, max_out, timeout, effort=None)
    fn send(&mut self, req: f::Post<'_>) -> f::Reply {
        assert!(!req.follow_redirects);
        assert_eq!(req.source, f::Source::Free);
        assert!(
            get(&req.headers, "Authorization") == &s("Bearer fixture"),
            "incorrect authorization header"
        );
        self.trace.push(Array(vec![
            s("POST"),
            s(req.endpoint),
            s(req.body),
            Float(req.timeout),
            get(&req.headers, "OpenAI-Project").clone(),
            get(&req.headers, "OpenAI-Organization").clone(),
        ]));
        let Json::Integer(status) = at(self.c, "status") else {
            panic!("status")
        };
        if let Some(mode) = self.c.get("curl_mode").and_then(Json::as_str) {
            let tmp = Temp(urandom::mkdtemp("pool-curl-").unwrap());
            let script = tmp.0.join("curl-fixture");
            let python = l18::interpreter::python();
            let source = include_str!("https_curl_fake.pyfragment");
            fs::write(&script, format!("#!{} -IS\n{source}", python.display())).unwrap();
            fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
            fs::write(tmp.0.join("calls"), "").unwrap();
            let stdout = if status.starts_with('-') {
                "000".to_owned()
            } else {
                let repeat = self.c.get("repeat").map_or(1, count);
                text(at(self.c, "answer")).repeat(repeat) + status
            };
            fs::write(tmp.0.join("reply0"), format!("{mode}\n{stdout}")).unwrap();
            return Curl::new(script).pool(req);
        }
        let body = text(at(self.c, "answer")).as_bytes().to_vec();
        match status.as_str() {
            "-1" | "-3" => f::Reply::Timeout,
            "-2" => f::Reply::Network,
            "200" => f::Reply::Success(body),
            _ => f::Reply::Http(status.parse().unwrap(), body),
        }
    }
}

// free_pool_call.py: def run(argv=None)
fn prepare(c: &Json) -> (&Path, Vec<String>) {
    let dir = Path::new(text(at(c, "dir")));
    fs::remove_dir_all(dir).unwrap();
    fs::create_dir(dir).unwrap();
    fs::write(dir.join("routing.json"), text(at(c, "routing"))).unwrap();
    fs::write(dir.join("machine.json"), text(at(c, "machine"))).unwrap();
    for (name, contents) in pairs(at(c, "files")) {
        fs::write(
            dir.join(name.as_str().expect("fixture filename")),
            text(contents),
        )
        .unwrap();
    }
    let args = array(at(c, "argv"))
        .iter()
        .map(|v| text(v).to_owned())
        .collect();
    (dir, args)
}

// free_pool_call.py: def _append(path, row)
fn files_after(dir: &Path) -> Json {
    Json::Object(
        fs::read_dir(dir)
            .unwrap()
            .map(|p| {
                let p = p.unwrap();
                (
                    p.file_name().into_string().unwrap().into(),
                    Json::string(fs::read_to_string(p.path()).unwrap()),
                )
            })
            .collect(),
    )
}

// free_pool_call.py: def main(argv=None)
fn cli(c: &Json) -> Json {
    let (dir, args) = prepare(c);
    let routing = dir.join("routing.json");
    let machine = dir.join("machine.json");
    let here = dir.to_str().unwrap();
    let settings = f::Settings {
        prog: "free_pool_call.py",
        columns: Some(c.get("columns").and_then(Json::as_str).unwrap_or("80")),
        here,
        home: (!get(c, "no_home").truthy()).then_some(dir),
        routing: &routing,
        machine: &machine,
    };
    let mut rt = Transport {
        c,
        trace: Vec::new(),
    };
    let parsed = match f::parse_args(
        &args,
        settings.prog,
        settings.columns,
        &f::load_routing_kinds(&routing),
    ) {
        Ok(v) => ok(v),
        Err(exit) => stream(exit, false),
    };
    let executed = match f::main(&args, &settings, &mut rt) {
        Ok(exit) => {
            let returned = !exit.stdout.starts_with("usage:") && exit.stderr.is_empty();
            stream(exit, returned)
        }
        Err(e) => result(Err(e)),
    };
    Array(vec![parsed, executed, Array(rt.trace), files_after(dir)])
}

// free_pool_call.py: def run(argv=None)
fn fixture(tmp: &Temp, index: usize, op: &str, args: &[&str]) -> Json {
    let dir = tmp.0.join(index.to_string());
    let root = dir.to_str().unwrap();
    let argv = Array(
        args.iter()
            .map(|t| Json::string(t.replace("{dir}", root)))
            .collect(),
    );
    Json::object(vec![
        ("op", s(op)),
        ("dir", s(root)),
        ("routing", s(CONFIG)),
        ("machine", s(MACHINE)),
        ("argv", argv),
        ("status", int(200)),
        ("answer", s(REPLIES[0])),
        ("availability", Bool(true)),
        (
            "files",
            Json::object(vec![
                ("prompt.txt", s("alpha\r\nbeta\n")),
                ("extra.txt", s("more")),
                ("task.json", s(r#"{"project":"jaryo"}"#)),
            ]),
        ),
    ])
}
const REPLIES: [&str; 11] = [
    r#"{"usage":{"total_tokens":42,"input_tokens":6,"output_tokens":36},"id":"resp","model":"a-2024-01-01","billing":{"payer":"openai"},"output":[{"content":[{"type":"output_text","text":"result"}]}]}"#,
    r#"{"model":"a","billing":{"payer":"developer"}}"#,
    r#"{"model":"a","billing":{"payer":"openai"}}"#,
    r#"{"model":"wrong","billing":{"payer":"openai"}}"#,
    r#"{"model":"a","billing":null,"usage":null}"#,
    r#"{"error":{"code":"not_found"}}"#,
    r#"{"error":{"code":"invalid-code"}}"#,
    r#"{"error":{"code":"insufficient_quota"}}"#,
    r#"{"error":{"message":"credit limit"}}"#,
    "not-json",
    r#"{"model":"a","billing":{"payer":"openai","notes":["lin_api_example"]}}"#,
];

// free_pool_call.py: def worst_cost(cfg, key, est_in, max_out)
fn check_prices(inputs: &[(&str, &str, i128)]) {
    for &(prices, ceiling, n) in inputs {
        let cfg = parse(&format!(
            r#"{{
            "models":{{"m":{{"group":"g","enabled":true,"max_output_tokens":1000,
                "max_total_tokens":5000,"price_usd_per_1m":{prices}}}}},
            "groups":{{"g":{{"fleet_ceiling":{ceiling}}}}},"limits":{{}},"routes":{{}}
        }}"#
        ));
        check_program(&cfg, strings(&["--dry-run", "--model", "m"]));
        let case = Json::object(vec![
            ("op", s("pricing")),
            ("cfg", cfg),
            ("n", int(n)),
            ("req", parse(r#"{"est_in":1,"max_out":1000}"#)),
            ("state", parse(r#"{"share":0.15,"used":{},"spent_usd":0}"#)),
        ]);
        compare(vec![case], |c| {
            let cfg = at(c, "cfg");
            Array(vec![
                result(f::worst_cost(cfg, "m", n, n).map(Float)),
                result(
                    f::size_or_budget_reason(cfg, "m", at(c, "req"), at(c, "state"))
                        .map(|v| v.map_or(Null, s)),
                ),
            ])
        });
    }
}

#[test]
// free_pool_call.py: def size_or_budget_reason(cfg, key, req, state)
fn quoted_routing_numbers() {
    check_prices(&[
        ("[1.5,2.5]", "1000000", 1000),
        (r#"["1.5","2.5"]"#, "1000000", 1000),
        ("[1.5,2.5]", r#""1000000""#, 1000),
    ]);
}

#[test]
// free_pool_call.py: def worst_cost(cfg, key, est_in, max_out)
fn unpack_price_pair() {
    check_prices(&[
        ("null", "1000000", 1),
        ("[1.0,2.0]", "1000000", 1000000),
        ("[1.0]", "1000000", 1),
        ("[1.0,2.0,9.0]", "1000000", 1000000),
        ("[]", "1000000", 1),
    ]);
}

#[test]
fn unavailable_ledger_blocks_planning_and_reports_unknown() {
    let tmp = Temp(urandom::mkdtemp("pool-unreadable-").unwrap());
    let mut cases = Vec::new();
    for args in [&["--dry-run", "--model", "a"][..], &["--budget-only"]] {
        let mut case = fixture(&tmp, cases.len(), "cli", args);
        let mut machine = parse(MACHINE);
        machine.set("extra_ledgers", strings(&["."]));
        case.set("machine", s(f::write(&machine)));
        cases.push(case);
    }
    compare(cases, cli);
    let machine = Json::object(vec![
        ("receipts_dir", s(tmp.0.to_str().unwrap())),
        ("machine_id", s("fixture")),
        ("share", Float(0.8)),
    ]);
    let cfg = parse(CONFIG);
    fs::create_dir(tmp.0.join(f::LEDGER_NAME)).unwrap();
    assert_eq!(
        f::usage_today(&cfg, &machine, DAY).unwrap_err().code,
        "BUDGET_UNAVAILABLE"
    );
    let report = f::budget_report(&cfg, &machine, DAY).unwrap();
    assert_eq!(at(&report, "error"), &s("BUDGET_UNAVAILABLE"));
    for (_, group) in pairs(at(&report, "groups")) {
        assert_eq!(at(group, "used"), &Null);
        assert_eq!(at(group, "billed_models_today"), &Null);
    }
}

#[test]
fn stale_lock_cleanup_respects_deadline() {
    let tmp = Temp(urandom::mkdtemp("pool-stale-").unwrap());
    let path = tmp.0.join(".free-pool-plan.lock");
    fs::File::create(&path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    drop(f::Lock::acquire(&tmp.0, Duration::ZERO, Duration::ZERO).unwrap());
    let held = f::Lock::acquire(&tmp.0, Duration::ZERO, Duration::from_secs(120)).unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    assert_eq!(
        f::Lock::acquire(&tmp.0, Duration::ZERO, Duration::ZERO)
            .map(drop)
            .unwrap_err()
            .code,
        "LEDGER_LOCK_BUSY"
    );
    drop(held);
    let released = fs::metadata(&path).unwrap().modified().unwrap();
    assert_eq!(released, std::time::UNIX_EPOCH);
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(f::Lock::acquire(&tmp.0, Duration::ZERO, Duration::ZERO).is_err());
}

#[test]
fn replaced_plan_lock_does_not_admit_two_holders() {
    let tmp = Temp(urandom::mkdtemp("pool-replaced-lock-").unwrap());
    let path = tmp.0.join(".free-pool-plan.lock");
    let holder = f::Lock::acquire(&tmp.0, Duration::ZERO, Duration::from_secs(120)).unwrap();
    fs::remove_file(&path).unwrap();
    fs::File::create(&path).unwrap();
    let ready = tmp.0.join("b.ready");
    let go = tmp.0.join("b.go");
    let held = tmp.0.join("b.held");
    let python = r#"
import os, sys
path, ready, go, held = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4]
real_open = os.open
def opener(name, flags, mode=0o777):
    fd = real_open(name, flags, mode)
    if name == path:
        open(ready, "w").close()
        while not os.path.exists(go):
            pass
    return fd
os.open = opener
from agiw import free_pool_call as f
lock = f._Lock(os.path.dirname(path), wait_s=5)
try:
    lock.__enter__()
except f.Refused:
    sys.exit(0)
open(held, "w").close()
sys.stdin.read()
lock.__exit__(None, None, None)
"#;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let mut child = std::process::Command::new("python3")
        .args([
            "-B",
            "-c",
            python,
            path.to_str().unwrap(),
            ready.to_str().unwrap(),
            go.to_str().unwrap(),
            held.to_str().unwrap(),
        ])
        .current_dir(root)
        .env("PYTHONPATH", root)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let start = std::time::Instant::now();
    while !ready.exists() {
        assert!(start.elapsed() < Duration::from_secs(2));
        std::thread::sleep(Duration::from_millis(10));
    }
    fs::remove_file(&path).unwrap();
    fs::File::create(&path).unwrap();
    let second =
        f::Lock::acquire(&tmp.0, Duration::from_secs(1), Duration::from_secs(120)).unwrap();
    fs::File::create(&go).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(!held.exists());
    drop(second);
    drop(child.stdin.take());
    let _ = child.wait();
    drop(holder);
}

#[test]
fn released_plan_lock_lets_an_old_excl_client_in_at_once() {
    let tmp = Temp(urandom::mkdtemp("pool-excl-lock-").unwrap());
    let path = tmp.0.join(".free-pool-plan.lock");
    drop(f::Lock::acquire(&tmp.0, Duration::ZERO, Duration::from_secs(120)).unwrap());
    let age = fs::metadata(&path)
        .unwrap()
        .modified()
        .unwrap()
        .elapsed()
        .unwrap_or_default();
    if fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .is_err()
    {
        assert!(age > Duration::from_secs(120));
        fs::remove_file(&path).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
    }
}

#[test]
fn python_and_rust_plan_locks_exclude_each_other() {
    let tmp = Temp(urandom::mkdtemp("pool-cross-lock-").unwrap());
    let path = tmp.0.join(".free-pool-plan.lock");
    let python = r#"
import fcntl, os, sys
path = sys.argv[1]
fd = os.open(path, os.O_RDWR | os.O_CREAT, 0o600)
fcntl.flock(fd, fcntl.LOCK_EX)
print("held", flush=True)
sys.stdin.read()
"#;
    let mut child = std::process::Command::new("python3")
        .args(["-B", "-c", python, path.to_str().unwrap()])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut ready = [0; 5];
    std::io::Read::read_exact(child.stdout.as_mut().unwrap(), &mut ready).unwrap();
    assert_eq!(&ready, b"held\n");
    assert_eq!(
        f::Lock::acquire(&tmp.0, Duration::ZERO, Duration::from_secs(120))
            .map(drop)
            .unwrap_err()
            .code,
        "LEDGER_LOCK_BUSY"
    );
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    let held = f::Lock::acquire(&tmp.0, Duration::ZERO, Duration::from_secs(120)).unwrap();
    let probe = fs::File::open(&path).unwrap();
    assert!(matches!(
        probe.try_lock(),
        Err(fs::TryLockError::WouldBlock)
    ));
    drop(held);
}

#[test]
fn null_usage_does_not_retire_a_reservation() {
    let tmp = Temp(urandom::mkdtemp("pool-null-usage-").unwrap());
    let cfg = parse(CONFIG);
    let dir = s(tmp.0.to_str().unwrap());
    let machine = Json::object(vec![("receipts_dir", dir.clone())]);
    let case = Json::object(vec![("op", s("usage")), ("cfg", cfg.clone()), ("dir", dir)]);
    fs::write(
        tmp.0.join(f::LEDGER_NAME),
        concat!(
            "{\"utc_day\":\"2024-01-01\",\"kind\":\"reservation\",\"reservation_id\":\"r\",\"est_tokens\":95,\"model\":\"a\",\"group\":\"official_1M\"}\n",
            "{\"utc_day\":\"2024-01-01\",\"kind\":\"usage\",\"reservation_id\":\"r\",\"total_tokens\":null,\"model\":\"a\",\"group\":\"official_1M\"}\n"
        ),
    )
    .unwrap();
    let (used, _) = f::usage_today(&cfg, &machine, DAY).unwrap();
    assert_eq!(at(&used, "official_1M"), &int(95));
    assert_eq!(
        oracle(SCRIPT, std::slice::from_ref(&case)),
        [usage(&cfg, &machine)]
    );
    fs::write(
        tmp.0.join(f::LEDGER_NAME),
        concat!(
            "{\"utc_day\":\"2024-01-01\",\"kind\":\"reservation\",\"reservation_id\":\"r\",\"est_tokens\":95,\"model\":\"a\",\"group\":\"official_1M\"}\n",
            "{\"utc_day\":\"2024-01-01\",\"kind\":\"usage\",\"reservation_id\":\"r\",\"total_tokens\":null,\"model\":\"a\",\"group\":\"official_1M\"}\n",
            "{\"utc_day\":\"2024-01-01\",\"kind\":\"usage\",\"reservation_id\":\"r\",\"total_tokens\":40,\"model\":\"a\",\"group\":\"official_1M\"}\n"
        ),
    )
    .unwrap();
    let (used, _) = f::usage_today(&cfg, &machine, DAY).unwrap();
    assert_eq!(at(&used, "official_1M"), &int(40));
    fs::write(
        tmp.0.join(f::LEDGER_NAME),
        "{\"utc_day\":\"2024-01-01\",\"kind\":\"usage\",\"reservation_id\":\"missing\",\"total_tokens\":null,\"model\":\"a\",\"group\":\"official_1M\"}\n",
    )
    .unwrap();
    assert_eq!(
        f::usage_today(&cfg, &machine, DAY).unwrap_err().code,
        "BUDGET_UNAVAILABLE"
    );
    fs::write(
        tmp.0.join(f::LEDGER_NAME),
        "{\"utc_day\":\"2023-12-31\",\"kind\":\"usage\",\"reservation_id\":\"old\",\"total_tokens\":null,\"model\":\"a\",\"group\":\"official_1M\"}\n",
    )
    .unwrap();
    let (used, _) = f::usage_today(&cfg, &machine, DAY).unwrap();
    assert_eq!(used, Json::object(vec![]));
    fs::write(
        tmp.0.join(f::LEDGER_NAME),
        concat!(
            "{\"utc_day\":\"2024-01-01\",\"kind\":\"reservation\",\"reservation_id\":\"r\",\"est_tokens\":95,\"model\":\"a\",\"group\":\"official_1M\"}\n",
            "{\"utc_day\":\"2024-01-01\",\"kind\":\"usage\",\"reservation_id\":\"r\",\"total_tokens\":null,\"model\":\"a\",\"group\":\"official_1M\",\"payer\":\"developer\"}\n"
        ),
    )
    .unwrap();
    let (_, billed) = f::usage_today(&cfg, &machine, DAY).unwrap();
    assert_eq!(at(&billed, "official_1M"), &Json::Array(vec![s("a")]));
    assert_eq!(oracle(SCRIPT, &[case]), [usage(&cfg, &machine)]);
}

#[test]
fn response_without_usage_charges_the_estimate() {
    let tmp = Temp(urandom::mkdtemp("pool-no-usage-").unwrap());
    let cfg = parse(CONFIG);
    let machine = Json::object(vec![
        ("receipts_dir", s(tmp.0.to_str().unwrap())),
        ("machine_id", s("fixture")),
    ]);
    let req = parse(
        r#"{"source":"spec","lane":"test","kind":null,"project":"nisi","prompt_sha256":"fixture","est_in":50,"max_out":45}"#,
    );
    f::append(
        &tmp.0.join(f::LEDGER_NAME),
        &parse(r#"{"utc_day":"2024-01-01","kind":"reservation","reservation_id":"sample","est_tokens":95,"model":"a","group":"official_1M"}"#),
    )
    .unwrap();
    let reservation = f::Reservation {
        key: "a".into(),
        route: Null,
        id: "sample".into(),
    };
    let response = parse(
        r#"{"id":"resp","model":"a","billing":{"payer":"openai"},"output":[{"content":[{"type":"output_text","text":"result"}]}]}"#,
    );
    let (code, result) =
        f::record_response(&cfg, &machine, &req, reservation, &response, || NOW).unwrap();
    assert_eq!(code, 0);
    assert_eq!(at(at(&result, "receipt"), "total_tokens"), &int(95));
    assert_eq!(at(at(&result, "receipt"), "input_tokens"), &Null);
    let (used, _) = f::usage_today(&cfg, &machine, DAY).unwrap();
    assert_eq!(at(&used, "official_1M"), &int(95));
}

#[test]
fn damaged_ledger_expires_and_append_preserves_line_boundaries() {
    let tmp = Temp(urandom::mkdtemp("pool-torn-").unwrap());
    let path = tmp.0.join(f::LEDGER_NAME);
    let machine = Json::object(vec![("receipts_dir", s(tmp.0.to_str().unwrap()))]);
    let cfg = parse(CONFIG);
    fs::write(&path, "{broken").unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_704_067_200))
        .unwrap();
    assert_eq!(
        f::usage_today(&cfg, &machine, DAY).unwrap_err().code,
        "BUDGET_UNAVAILABLE"
    );
    assert!(f::usage_today(&cfg, &machine, "2024-01-02").is_ok());
    let mut row = parse(r#"{"model":"a","tokens":9,"utc_day":"2024-01-02"}"#);
    f::append(&path, &row).unwrap();
    row.set("prior_damage_line", int(1));
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        format!("{{broken\n{}", f::write(&row))
    );
    let (used, _) = f::usage_today(&cfg, &machine, "2024-01-02").unwrap();
    assert_eq!(at(&used, "official_1M"), &int(9));
    fs::write(&path, format!("{{broken\n{}{{new", f::write(&row))).unwrap();
    assert_eq!(
        f::usage_today(&cfg, &machine, "2024-01-02")
            .unwrap_err()
            .code,
        "BUDGET_UNAVAILABLE"
    );
}

#[test]
fn incomplete_response_keeps_usage_and_text() {
    let tmp = Temp(urandom::mkdtemp("pool-partial-").unwrap());
    let mut case = fixture(
        &tmp,
        0,
        "call",
        &[
            "--model", "a", "--prompt", "test", "--source", "code", "--lane", "test",
        ],
    );
    let mut response = parse(REPLIES[0]);
    response.set("status", s("incomplete"));
    case.set("response", response.clone());
    case.set("answer", s(f::write(&response)));
    compare(vec![case], direct);
    let machine = Json::object(vec![
        ("receipts_dir", s(tmp.0.to_str().unwrap())),
        ("machine_id", s("fixture")),
    ]);
    let req = parse(
        r#"{"source":"spec","lane":"test","kind":null,"project":"nisi","prompt_sha256":"fixture"}"#,
    );
    let reservation = f::Reservation {
        key: "a".into(),
        route: Null,
        id: "test".into(),
    };
    let (code, result) = f::record_response(
        &parse(CONFIG),
        &machine,
        &req,
        reservation,
        &response,
        || NOW,
    )
    .unwrap();
    assert_ne!(code, 0);
    assert_eq!(at(&result, "status"), &s("incomplete"));
    assert_eq!(at(&result, "output_text"), &s("result"));
    assert_eq!(at(at(&result, "receipt"), "outcome"), &s("INCOMPLETE"));
    assert_eq!(at(at(&result, "receipt"), "total_tokens"), &int(42));
}

// free_pool_call.py: def usage_today(cfg, machine, day=None)
fn check_usage(count: &str) {
    let tmp = Temp(urandom::mkdtemp("pool-usage-").unwrap());
    let mut commands = Vec::new();
    for value in ["12.75", count] {
        let row = format!(r#"{{"utc_day":"{DAY}","total_tokens":{value}}}"#);
        fs::write(tmp.0.join(f::LEDGER_NAME), &row).unwrap();
        let cfg = parse(CONFIG);
        let dir = s(tmp.0.to_str().unwrap());
        let case = Json::object(vec![
            ("op", s("usage")),
            ("cfg", cfg.clone()),
            ("dir", dir.clone()),
        ]);
        let machine = Json::object(vec![("receipts_dir", dir)]);
        assert_eq!(oracle(SCRIPT, &[case]), [usage(&cfg, &machine)]);
        let rows = format!(
            r#"{{"utc_day":"{DAY}","response_id":"x","model":"a","tokens":10}}
{{"utc_day":"{DAY}","response_id":"x","model":"a","tokens":{value}}}
{{"utc_day":"{DAY}","model":"a","tokens":7}}"#
        );
        for argv in [&["--budget-only"][..], &["--dry-run", "--model", "a"]] {
            let mut command = fixture(&tmp, commands.len(), "cli", argv);
            command.set("files", Json::object(vec![(f::LEDGER_NAME, s(&rows))]));
            commands.push(command);
        }
    }
    compare(commands, cli);
}

#[test]
// free_pool_call.py: def usage_today(cfg, machine, day=None)
fn large_float_tokens() {
    check_usage("1e39");
}

#[test]
// free_pool_call.py: def usage_today(cfg, machine, day=None)
fn large_integer_tokens() {
    check_usage("170141183460469231731687303715884105728");
}

#[test]
// free_pool_call.py: def utc_now()
fn before_epoch() {
    let times = [123456_i64, -86_400_000_000, -1];
    let cases = times.map(|us| Json::object(vec![("op", s("clock")), ("us", int(us.into()))]));
    let cfg = parse(CONFIG);
    let machine = parse(MACHINE);
    let req = parse(r#"{"source":"","lane":"","kind":"","project":"","prompt_sha256":""}"#);
    for (us, expected) in times.into_iter().zip(oracle(SCRIPT, &cases)) {
        let delta = Duration::from_micros(us.unsigned_abs());
        let epoch = std::time::UNIX_EPOCH;
        let now = f::utc_at(if us < 0 { epoch - delta } else { epoch + delta });
        let row = f::base_row(&cfg, &machine, &req, "a", now);
        assert_eq!(
            Array(vec![s(f::utc_day(now)), at(&row, "at").clone()]),
            expected
        );
    }
}

#[test]
// free_pool_call.py: def main(argv=None)
fn help_without_home() {
    let tmp = Temp(urandom::mkdtemp("pool-home-").unwrap());
    let mut missing = fixture(&tmp, 1, "cli", &["--help"]);
    missing.set("no_home", Bool(true));
    compare(vec![fixture(&tmp, 0, "cli", &["--help"]), missing], cli);
}

// free_pool_call.py: def main(argv=None)
fn check_program(cfg: &Json, argv: Json) {
    let program = checkout_bin::binary("free-pool-call");
    let case = Json::object(vec![
        ("op", s("program")),
        ("binary", s(program.path().to_str().unwrap())),
        ("cfg", cfg.clone()),
        ("argv", argv),
    ]);
    let replies = oracle(SCRIPT, &[case]);
    let pair = array(&replies[0]);
    assert_eq!(pair[0], pair[1]);
}

#[test]
// free_pool_call.py: def _free_pool_key(machine)
fn default_path_preserves_home_bytes() {
    for home in [OsStr::new("/tmp/hôme"), OsStr::from_bytes(b"/tmp/h\xffome")] {
        let case = Json::object(vec![("op", s("default_path")), ("home", s(fsdecode(home)))]);
        let path = f::expanduser(f::DEFAULT_KEY_ENV_PATH, Some(Path::new(home)));
        assert_eq!(oracle(SCRIPT, &[case]), [s(path)]);
    }
}

#[test]
// free_pool_call.py: def _read_prompt(args)
fn positional_filename_bytes() {
    for name in [OsStr::new("missing"), OsStr::from_bytes(b"\xff")] {
        check_program(&parse(CONFIG), Array(vec![s(fsdecode(name))]));
        check_program(
            &parse(CONFIG),
            Array(vec![s("--prompt-file"), s(fsdecode(name))]),
        );
    }
}

const CALL_TAGS: [&str; 3] = ["--source=spec", "--lane=test", "--project=nisi"];

#[test]
// free_pool_call.py: def _request(cfg, args, text, meta)
fn public_project_flags() {
    let tmp = Temp(urandom::mkdtemp("pool-public-").unwrap());
    let flags: &[&[&str]] = &[
        &["--existing-public=louiscalata/NiSi"],
        &["--destined-public=jaryo"],
        &[r"--destined-public=  host/org\AGIW_Suite  "],
        &["--repo=org/other", "--existing-public=org/old-phone-os"],
        &["--existing-public=someone/other"],
        &["--destined-public=someone/other"],
        &["--existing-public=org/nisi/"],
        &["--existing-public=other", "--destined-public=nisi"],
        &["--existing-public=  ", "--destined-public=jaryo"],
        &["--existing-public=", "--destined-public=org/nisi"],
        &["--repo=org/opos", "--existing-public=org/nisi"],
        &[
            "--project=jaryo",
            "--repo=org/opos",
            "--destined-public=nisi",
        ],
    ];
    let mut cases = Vec::new();
    for extra in flags {
        let mut args = vec!["--model=a", "--prompt=x", "--source=code", "--lane=test"];
        args.extend_from_slice(extra);
        cases.push(fixture(&tmp, cases.len(), "cli", &args));
    }
    compare(cases, cli);
}

#[test]
// free_pool_call.py: def disable_for_day(machine, model_id, detail)
fn payer_disable_files() {
    let tmp = Temp(urandom::mkdtemp("pool-payer-").unwrap());
    let mut args = CALL_TAGS.to_vec();
    args.extend(["--model=a", "--prompt=x"]);
    let mut cases = Vec::new();
    for initial in [None, Some("{"), Some("[]"), Some(r#"{"b":true}"#)] {
        let mut c = fixture(&tmp, cases.len(), "cli", &args);
        c.set("answer", s(REPLIES[1]));
        let mut files = at(&c, "files").clone();
        files.set("free-pool-disabled.json.tmp", s("unrelated"));
        if let Some(contents) = initial {
            files.set("free-pool-disabled.json", s(contents));
        }
        c.set("files", files);
        cases.push(c);
    }
    // The long name fits with ".lock" but not with the PID and timestamp suffix.
    let long_name = "n".repeat(248);
    for path in ["missing/disabled.json", long_name.as_str(), "bad\0path"] {
        let mut c = fixture(&tmp, cases.len(), "cli", &args);
        c.set("answer", s(REPLIES[1]));
        let mut machine = parse(MACHINE);
        machine.set("disabled_file", s(path));
        c.set("machine", s(f::write(&machine)));
        cases.push(c);
    }
    compare(cases, cli);
}

#[test]
// free_pool_call.py: def _record_response(cfg, machine, req, key, reservation_id, route, data)
fn payer_refusal_crosses_midnight_at_disable_lock() {
    const BEFORE: i128 = 1_704_153_599; // 2024-01-01 23:59:59 UTC
    const AFTER: i128 = BEFORE + 2;
    const SECOND: f::UnixNanos = 1_000_000_000;
    let req = parse(
        r#"{
        "source":"spec","lane":"test","kind":null,"project":"nisi",
        "prompt_sha256":"fixture","est_in":1,"max_out":500
    }"#,
    );
    let case = Json::object(vec![
        ("before", int(BEFORE)),
        ("after", int(AFTER)),
        ("cfg", parse(CONFIG)),
        ("req", req),
        ("response", parse(REPLIES[1])),
    ]);
    let python = r#"
import contextlib, datetime, json
from pathlib import Path
from agiw import free_pool_call as f

c = json.loads(sys.stdin.readline())
machine = {"machine_id": "fixture", "receipts_dir": ".", "disabled_file": "disabled.json"}
now = c["before"]
exclusive = f._exclusive

@contextlib.contextmanager
def cross_midnight(path):
    global now
    with exclusive(path):
        now = c["after"]
        yield

f._exclusive = cross_midnight
f.utc_now = lambda: datetime.datetime.fromtimestamp(now, datetime.timezone.utc)
reply = f._record_response(c["cfg"], machine, c["req"], "a", "sample", [], c["response"])
print(json.dumps([reply, Path("disabled.json").read_text(), f.load_disabled(machine)]))
"#;
    let expected = oracle(python, std::slice::from_ref(&case));
    let tmp = Temp(urandom::mkdtemp("pool-midnight-").unwrap());
    let path = tmp.0.join("disabled.json");
    let lock = tmp.0.join("disabled.json.lock");
    let machine = Json::object(vec![
        ("machine_id", s("fixture")),
        ("receipts_dir", s(tmp.0.to_str().unwrap())),
        ("disabled_file", s(path.to_str().unwrap())),
    ]);
    let reservation = f::Reservation {
        key: "a".into(),
        id: "sample".into(),
        route: Array(vec![]),
    };
    // Advance only while a separate descriptor confirms the writer holds the lock.
    let now = || {
        if !lock.exists() {
            return BEFORE * SECOND;
        }
        let probe = fs::File::open(&lock).unwrap();
        assert!(matches!(
            probe.try_lock(),
            Err(fs::TryLockError::WouldBlock)
        ));
        AFTER * SECOND
    };
    let (code, reply) = f::record_response(
        at(&case, "cfg"),
        &machine,
        at(&case, "req"),
        reservation,
        at(&case, "response"),
        now,
    )
    .unwrap();
    let active = f::load_disabled(&machine, &f::utc_day(AFTER * SECOND));
    assert!(active.contains_key("a"));
    let actual = Array(vec![
        Array(vec![int(code.into()), reply]),
        s(fs::read_to_string(path).unwrap()),
        active,
    ]);
    assert_eq!(f::write(&actual), f::write(&expected[0]));
}

// free_pool_call.py: def disable_for_day(machine, model_id, detail)
fn disable(c: &Json) -> Json {
    let tmp = Temp(urandom::mkdtemp("pool-disable-").unwrap());
    let root = &tmp.0;
    let path = root.join("disabled.json");
    let machine = Json::object(vec![
        ("disabled_file", s(path.to_str().unwrap())),
        ("receipts_dir", s(root.join("one").to_str().unwrap())),
    ]);
    let mut peer = machine.clone();
    peer.set("receipts_dir", s(root.join("two").to_str().unwrap()));
    let detail = at(c, "detail");
    let mode = text(at(c, "mode"));
    let now = || NOW;
    let mut observed = Vec::new();
    if mode == "unreadable" {
        std::os::unix::fs::symlink("disabled.json", &path).unwrap();
        observed.push(done(f::disable_for_day(&machine, "a", detail, now)));
        observed.push(Bool(path.is_symlink()));
        fs::remove_file(&path).unwrap();
    } else if mode == "invalid-utf8" {
        fs::write(&path, [0xff]).unwrap();
        observed.push(done(f::disable_for_day(&machine, "a", detail, now)));
    } else if mode == "replace" {
        fs::write(&path, text(at(c, "before"))).unwrap();
        let wait = Duration::from_millis(50);
        let failed = f::disable_for_day_with(&machine, "a", detail, now, wait, |src, dst| {
            let prefix = format!("{}.{}.", path.display(), std::process::id());
            let stamp = src
                .to_str()
                .unwrap()
                .strip_prefix(&prefix)
                .and_then(|name| name.strip_suffix(".tmp"))
                .and_then(|ns| ns.parse::<u128>().ok());
            observed.push(Bool(stamp.is_some() && dst == path.as_path()));
            observed.push(s(fs::read_to_string(src).unwrap()));
            // A writer with a different receipts directory must still time out here.
            observed.push(done(f::disable_for_day_with(
                &peer,
                "b",
                detail,
                now,
                wait,
                |a, b| fs::rename(a, b),
            )));
            Err(std::io::ErrorKind::NotFound.into())
        });
        observed.push(done(failed));
        observed.push(files_after(root));
        observed.push(done(f::disable_for_day(&peer, "b", detail, now)));
    } else {
        fs::write(&path, text(at(c, "before"))).unwrap();
        let second = if mode == "same" { &machine } else { &peer };
        let ready = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                ready.wait();
                f::disable_for_day(&machine, "A-2024-01-01", detail, now).unwrap();
            });
            ready.wait();
            f::disable_for_day(second, "B", detail, now).unwrap();
        });
    }
    let lock = fs::metadata(root.join("disabled.json.lock")).unwrap();
    Array(vec![
        Array(observed),
        int((lock.permissions().mode() & 0o7777).into()),
        files_after(root),
    ])
}

#[test]
// free_pool_call.py: def _exclusive(path, wait_s=15.0)
fn disabled_file_locking_and_failures() {
    let cases = ["unreadable", "invalid-utf8", "replace", "same", "shared"]
        .into_iter()
        .map(|mode| {
            Json::object(vec![
                ("op", s("disable")),
                ("mode", s(mode)),
                ("before", s("{\"kept\":true}\n")),
                ("detail", parse(r#"{"source":"code","lane":"test"}"#)),
            ])
        })
        .collect();
    compare(cases, disable);
}

#[test]
// free_pool_call.py: def _free_pool_key(machine)
fn key_file_setting_types() {
    let tmp = Temp(urandom::mkdtemp("pool-key-type-").unwrap());
    let path = tmp.0.join("machine.json");
    let args = [
        "--machine-config",
        path.to_str().unwrap(),
        "--model=a",
        "--prompt=x",
    ];
    for field in ["key_env_file", "key_file"] {
        for value in [int(0), s("~/missing"), int(1), Bool(true), strings(&["x"])] {
            let mut machine =
                parse(r#"{"receipts_dir":"~/receipts","disabled_file":"~/disabled"}"#);
            machine.set(field, value);
            fs::write(&path, f::write(&machine)).unwrap();
            check_program(&parse(CONFIG), strings(&[&CALL_TAGS[..], &args].concat()));
        }
    }
}

// free_pool_call.py: def post(machine, model_id, prompt, max_out, timeout, effort=None)
fn curl_case(tmp: &Temp, index: usize, args: &[&str], mode: &str) -> Json {
    let mut case = fixture(tmp, index, "cli", &[&CALL_TAGS[..], args].concat());
    case.set(
        "routing",
        s(
            r#"{"groups":{"g":{"fleet_ceiling":8000}},"routes":{},"models":{
        "m":{"group":"g","enabled":true},"gpt-5.4-mini":{"group":"g","enabled":true}}}"#,
        ),
    );
    case.set("machine", s(r#"{"receipts_dir":"."}"#));
    case.set("curl_mode", s(mode));
    case
}

#[test]
// free_pool_call.py: def post(machine, model_id, prompt, max_out, timeout, effort=None)
fn oversized_payment_required() {
    let tmp = Temp(urandom::mkdtemp("pool-http-").unwrap());
    let args = ["--model=m", "--prompt=x", "--max-output=10"];
    let mut cases = vec![
        curl_case(&tmp, 0, &args, "0"),
        curl_case(&tmp, 1, &args, "oversize"),
    ];
    for c in &mut cases {
        c.set("status", int(402));
        c.set("answer", s("a"));
    }
    cases[1].set("repeat", int(9_000_000));
    compare(cases, cli);
}

#[test]
// free_pool_call.py: def post(machine, model_id, prompt, max_out, timeout, effort=None)
fn subnanosecond_client_timeout() {
    let tmp = Temp(urandom::mkdtemp("pool-timeout-").unwrap());
    let mut cases = Vec::new();
    for timeout in ["0", "120", "1e-10"] {
        let args = [
            "--model=gpt-5.4-mini",
            "--prompt=hi",
            "--max-output=16",
            "--timeout",
            timeout,
        ];
        let mut c = curl_case(&tmp, cases.len(), &args, "28");
        c.set("status", int(-1));
        cases.push(c);
    }
    compare(cases, cli);
}

const INVALID_AUTH_SAMPLES: [&str; 5] = ["a\rb", "a\nb", "a\r\nb", "éπ", "a💡b"];

#[test]
// free_pool_call.py: def post(machine, model_id, prompt, max_out, timeout, effort=None)
fn post_validates_headers_before_send() {
    let mut cases = Vec::new();
    let fixture = |project, org| {
        Json::object(vec![
            ("op", s("headers")),
            ("availability", Bool(true)),
            ("status", int(200)),
            ("answer", s("{}")),
            (
                "machine",
                Json::object(vec![("openai_project", project), ("openai_org", org)]),
            ),
        ])
    };
    let values = [
        "",
        "ok",
        "öÿ",
        "\n",
        "\r",
        "\r\n",
        "a\rb",
        "a\nb",
        "a\r\nb",
        "\r x",
        "a\n b",
        "a\r\n\tb",
        "\n\rx",
        "'\t\\\n",
        "'\"\r\0é",
        "ñ\nπ",
        "a☃",
        "é💡",
        "åπ♫\r",
        "αéβ",
        "\u{80}\u{ad}\u{ff}\n",
    ];
    for value in values {
        cases.push(fixture(s(value), Null));
        cases.push(fixture(Null, s(value)));
    }
    cases.push(fixture(s("one\r"), s("twoπ")));
    cases.push(fixture(s("oneπ"), s("two\r")));
    cases.push(fixture(int(5), Bool(true)));
    let mut auth_cases = Vec::new();
    for sample in INVALID_AUTH_SAMPLES {
        let mut case = fixture(s("project\n"), s("orgπ"));
        case.set("sample", s(sample));
        auth_cases.push(case);
        // Keep comparing the full Python diagnostic for these bytes on an ordinary header.
        cases.push(fixture(s(format!("Bearer {sample}")), s("orgπ")));
    }
    let (mut seed, count) = l18::fuzz();
    for _ in 0..count {
        let mut random = || values[l18::next(&mut seed) as usize % values.len()];
        let project = format!("{}{}", random(), random());
        cases.push(fixture(s(&project), s(random())));
    }
    let post = |c: &Json| {
        let mut rt = Transport {
            c,
            trace: Vec::new(),
        };
        let posted = f::post(at(c, "machine"), "a", "sample", 500, 120.0, &Null, &mut rt);
        if c.contains_key("sample") {
            let err = posted.as_ref().unwrap_err();
            assert!(!format!("{err:?}").contains("Bearer"));
            assert!(rt.trace.is_empty());
        }
        Array(vec![result(posted), Array(rt.trace)])
    };
    compare(cases, post);

    // Only the exception message is private. Check the class, streams and trace verbatim.
    let expected = oracle(SCRIPT, &auth_cases);
    for (c, reply) in auth_cases.iter().zip(expected) {
        let [response, trace] = array(&reply) else {
            panic!("post result")
        };
        let [error, out, err] = array(response) else {
            panic!("streams")
        };
        let [class, _] = array(error) else {
            panic!("exception")
        };
        let redacted = Array(vec![class.clone(), s("Invalid header value")]);
        let response = Array(vec![redacted, out.clone(), err.clone()]);
        assert_eq!(post(c), Array(vec![response, trace.clone()]));
    }
}

#[test]
// free_pool_call.py: def main(argv=None)
fn invalid_authorization_cli_matches_python() {
    let tmp = Temp(urandom::mkdtemp("pool-auth-").unwrap());
    let mut args = CALL_TAGS.to_vec();
    args.extend(["--model=a", "--prompt=x"]);
    let mut commands = Vec::new();
    for sample in INVALID_AUTH_SAMPLES {
        let mut c = fixture(&tmp, commands.len(), "cli", &args);
        c.set("sample", s(sample));
        commands.push(c);
    }
    // The CLI fixture normally uses a valid fake. Inject the same malformed samples.
    let inject = r#"
from agiw import free_pool_call as f
main = f.main
def main_with_sample(argv):
    with patch.object(f, "load_api_key", return_value=c["sample"]):
        return main(argv)
f.main = main_with_sample
"#;
    let expected = oracle(&format!("{inject}\n{SCRIPT}"), &commands);
    for (c, reply) in commands.iter().zip(expected) {
        assert_eq!(f::write(&cli(c)), f::write(&reply));
    }
}

#[test]
// free_pool_call.py: def main(argv=None)
fn command_and_receipts() {
    let tmp = Temp(urandom::mkdtemp("pool-cli-").expect("mkdtemp"));
    let args: &[&[&str]] = &[
        &["--help"],
        &["--budget-only"],
        &["--bogus"],
        &["--prompt"],
        &["--p"],
        &["--max-output", "no"],
        &["--timeout", "bad"],
        &["--record", "a"],
        &["--record", "a", "10"],
        &["--record", "a", "170141183460469231731687303715884105728"],
        &[
            "--record",
            "a",
            " -００_２0000000000000000000000000000000000000000 ",
        ],
        &["--record", "b", "bad"],
        &["--record", "bad", "123"],
        &["--kind", "docs", "--dry-run"],
        &["--model", "a", "--precheck-only"],
        &["--model", "a", "--precheck-only", "--json"],
        &["--k", "docs", "--dry", "--prompt=nice"],
        &["--dry-run", "--hard"],
        &[
            "--private",
            "--strict-free",
            "--opt-in-astra",
            "--budget-only",
        ],
        &["--dry-run", "--model", "a", "--max-output", "0"],
        &["--dry-run", "--model", "a", "--max-output", "16001"],
        &["--prompt", " "],
        &["--prompt", "x"],
        &["--prompt", "a", "--source", "spec", "--lane", "test"],
        &["--prompt", "a", "--security"],
        &["--kind", "security", "--prompt", "a"],
        &[
            "--prompt",
            "a",
            "--source",
            "code",
            "--lane",
            "test",
            "--repo",
            "test/nisi",
            "--timeout",
            "0",
        ],
        &[
            "--task-json",
            "{dir}/task.json",
            "--prompt-file",
            "{dir}/prompt.txt",
            "--file",
            "{dir}/extra.txt",
            "--model",
            "a",
            "--source",
            "spec",
            "--lane",
            "test",
        ],
        &[
            "{dir}/prompt.txt",
            "--file",
            "{dir}/extra.txt",
            "--dry-run",
            "--kind",
            "docs",
        ],
        &["--kind", "docs", "--file", "{dir}/missing.txt", "--dry-run"],
        &["--kind", "blocked", "--dry-run"],
        &[
            "--dry-run",
            "--kind",
            "docs",
            "--est-tokens",
            "4000",
            "--no-reroute",
        ],
        &[
            "--kind",
            "docs",
            "--dry-run",
            "--task-json",
            "{dir}/missing",
        ],
        &["--dry-run", "--kind", "local"],
        &["--prompt", "https://notion.so/example", "--dry-run"],
        &["--record", "a", "-2"],
        &["--record=a", "2"],
        &["--record", "a", "--budget-only"],
        &[
            "--kind",
            "docs",
            "--precheck-only",
            "--prompt",
            "a",
            "--existing-public",
            "repo",
        ],
        &["--precheck-only", "--model", "a", "--est-tokens", "4000"],
    ];
    let mut cases: Vec<Json> = args
        .iter()
        .enumerate()
        .map(|(index, args)| fixture(&tmp, index, "cli", args))
        .collect();
    let mut help = fixture(&tmp, cases.len(), "cli", &["--help"]);
    let mut cfg = parse(CONFIG);
    cfg.set(
        "routes",
        parse(r#"{"\udcff":["a"],"\\udcff":["a"],"z":["a"]}"#),
    );
    help.set("routing", s(f::write(&cfg)));
    cases.push(help);
    let mut narrow = fixture(&tmp, cases.len(), "cli", &["--help"]);
    cfg.set("routes", parse(r#"{"\u00a0 ABCDEFGHIJK":["a"]}"#));
    narrow.set("routing", s(f::write(&cfg)));
    narrow.set("columns", s("17"));
    cases.push(narrow);
    let (mut seed, count) = l18::fuzz();
    let statuses = [
        200, 200, 200, 200, 200, 400, 400, 429, 503, 200, 402, 307, 404, -1, -2, -3,
    ];
    for ix in 0..statuses.len() + count {
        let mut rand = |n: usize| {
            if ix < statuses.len() {
                ix % n
            } else {
                l18::next(&mut seed) as usize % n
            }
        };
        let mut c = fixture(
            &tmp,
            cases.len(),
            "cli",
            &[
                "--model",
                "a",
                "--prompt",
                "hello π",
                "--lane",
                "test",
                "--source",
                "spec",
                "--project",
                "agiw-suite",
            ],
        );
        c.set("status", int(statuses[rand(statuses.len())]));
        c.set("answer", s(REPLIES[rand(REPLIES.len())]));
        c.set("availability", Bool(ix < statuses.len() || rand(10) != 0));
        cases.push(c);
    }
    for value in ["project\r\nbad", "projectπ"] {
        let mut c = fixture(
            &tmp,
            cases.len(),
            "cli",
            &[
                "--model",
                "a",
                "--prompt",
                "sample",
                "--source",
                "spec",
                "--lane",
                "test",
                "--project",
                "agiw-suite",
            ],
        );
        let mut machine = parse(MACHINE);
        machine.set("openai_project", s(value));
        c.set("machine", s(f::write(&machine)));
        cases.push(c);
    }
    compare(cases, cli)
}

// free_pool_call.py: def usage_today(cfg, machine, day=None)
fn usage(cfg: &Json, machine: &Json) -> Json {
    result(f::usage_today(cfg, machine, DAY).map(|(used, billed)| Array(vec![used, billed])))
}

// free_pool_call.py: def load_machine(cfg, path=None)
fn state(c: &Json) -> Json {
    let (dir, argv) = prepare(c);
    let root = dir.to_str().unwrap();
    let path = dir.join("routing.json");
    let cfg = at(c, "cfg");
    let kinds = f::load_routing_kinds(&path);
    let machine = f::load_machine(cfg, &dir.join("machine.json"), root, Some(dir)).unwrap();
    let args = f::parse_args(&argv, "free_pool_call.py", Some("80"), &kinds).unwrap();
    let (names, prompt) = f::read_prompt(&args).unwrap();
    let req = f::request(cfg, &args, &prompt, &Json::object(vec![])).unwrap();
    let busy = {
        let _hold = f::Lock::acquire(dir, Duration::ZERO, Duration::from_secs(120)).unwrap();
        done(f::Lock::acquire(dir, Duration::ZERO, Duration::from_secs(120)).map(drop))
    };
    let reservation = f::Reservation {
        key: "a".into(),
        route: Null,
        id: "sample".into(),
    };
    let mut out = vec![
        result(f::load_routing(&path)),
        ok(machine.clone()),
        result(f::load_task_json(Some(&dir.join("task.json")))),
        ok(s(f::local_path("./spec/../text", root, Some(dir)))),
        ok(Array(kinds.into_iter().map(Json::string).collect())),
        result(f::read_rows(&dir.join("legacy")).map(Array)),
        ok(Array(
            f::ledger_paths(&machine).into_iter().map(s).collect(),
        )),
        usage(cfg, &machine),
        ok(f::load_disabled(&machine, DAY)),
        ok(Bool(f::credit_blocked(&machine))),
        result(f::budget_report(cfg, &machine, DAY)),
        ok(Array(vec![
            Array(names.into_iter().map(s).collect()),
            s(&prompt),
        ])),
        ok(req.clone()),
        done(f::check_real_call(&args, &req)),
        match f::offline(cfg, &machine, &args, &req, DAY) {
            Ok(t) => stream(
                f::Exit {
                    code: 0,
                    stdout: t.into(),
                    stderr: String::new(),
                },
                true,
            ),
            Err(e) => result(Err(e)),
        },
        ok(f::base_row(cfg, &machine, &req, "a", NOW)),
        busy,
        written(f::write(&req)),
    ];
    out.extend([
        done(f::append(&dir.join("appended"), &req)),
        done(f::disable_for_day(
            &machine,
            "b",
            &parse(r#"{"cause":"fixture"}"#),
            || NOW,
        )),
        done(f::mark_credit_exhausted(&machine, &int(402), NOW)),
        ok(Bool(f::credit_blocked(&machine))),
        ok(f::load_disabled(&machine, DAY)),
        result(f::finish(
            cfg,
            &machine,
            &req,
            &reservation,
            &Json::object(vec![]),
            NOW,
        )),
        usage(cfg, &machine),
        ok(at(&f::base_row(cfg, &machine, &req, "a", NOW), "at").clone()),
        files_after(dir),
    ]);
    Array(out)
}

// free_pool_call.py: def _row_day(row)
fn check_row_days(stamps: impl IntoIterator<Item = impl Into<json::PyStr>>) {
    let rows: Vec<_> = stamps
        .into_iter()
        .map(|stamp| Json::object(vec![("op", s("row_day")), ("at", s(stamp))]))
        .collect();
    for (row, expected) in rows.iter().zip(oracle(SCRIPT, &rows)) {
        assert_eq!(result(f::row_day(row)), expected, "{}", text(at(row, "at")));
    }
}

#[test]
// free_pool_call.py: def _row_day(row)
fn row_day_date_spellings() {
    check_row_days([
        "2026-12-19",
        "2026-12-19T10:11:12Z",
        "2026-12-19T10:11:12+00:00",
        "2026-12-19T10:11:12.5Z",
        "2026-12-19 10:11",
        "20261219T101112Z",
        "2026-12-19T10",
        "2026-12-19T1011",
        "2026-W51-6",
        "2026W516",
        "2026-W51",
        "2026-W51-6T10:11:12Z",
        "20261219",
        "2026-12-19T10:11:12+05:30:15",
        "2026-12-19T10:11:12-23:59:59.5",
        "2026-12-19T23:59:59-00:00:01",
        "2026-12-19T10:11:12+0530",
        "2026-12-19T10:11:12+05",
        "2026-12-19T10:11:12+053015",
        "2026-12-19T24:00:00Z",
        "2026-12-19T24:00Z",
        "2026-12-19T10:11:12.1234567Z",
        "2026-12-19T10:11:12,5Z",
        "2026-12-19T10:11:12.Z",
        "2026-12-19T10:11:12z",
        "2026-12-19T10:11:12.12٣456Z",
        "٢٠٢٦-12-19T10:11:12Z",
        "2026-12-19T10:11:1٣Z",
        "2026-1-2T3:4:5Z",
        "2026-12-9T10:11:12Z",
        "2026-12-19T1:02:03+0000",
        " 2026-12-19",
        "2026-12-19 ",
        "2026-12-19T10:11:12 +0000",
        "2026-12-19T10:11:12 Z",
        "2026-12-19t10:11:12Z",
        "2026-12-19😀10:11:12Z",
        "0001-01-01T00:00:00+01:00",
        "9999-12-31T23:59:59-01:00",
        "0001-01-01T00:00:00Z",
        "9999-12-31T23:59:59Z",
        "2026-12-19T10:11:60Z",
        "2026-12-19T10:11:61Z",
        "2026-02-29",
        "2026-12-19T",
        "2026-12-19T10:1112Z",
        "2026-12-19T1011:12Z",
        "202612-19",
        "2026-1219",
        "2026-12-19T10:11:12+24:00",
        "2026-12-19T10:11:12-0000",
        "2026-12-19T10:11:12+05:3",
        "",
        "x",
    ]);
}

#[test]
// free_pool_call.py: def _row_day(row)
fn row_day_strptime_and_zone_boundaries() {
    check_row_days([
        "٢٠٢٤-1- 1t ٣:٤:٥+٠٥:3٠:0١.٢",
        "2024-1-1T1:2:3+05",
        "2024-1-1T1:2:3+00:60",
        "2024-1-1T1:2:3+0530:00",
        "2024-1-1T1:2:3+000000.1234567",
        "2024-١-1T1:2:3Z",
        "2024-01-01T00:00:00ZZ",
        "2024-01-01T00:00:00Z+01",
        "2024-W15-00012345 +02",
        "2024-01-01T00012345678 Z",
        "2024-01-01T000123456789 Z",
        "2024-01-01T00:00:00:5+00:00:00:7",
        "2024-01-01T00:00:00:123456 Z",
        "2024-01-01T00:00:00:",
        "2024-01-01T00:00:00\0",
        "2024-01-01T00\0x+01",
        "2024-01-01T00:00:00.5\0",
        "2024-01-01T00:00:00.123456\0x",
        "0001-01-01T00:00:00+00:00:00.000001",
        "9999-12-31T23:59:59.999999-00:00:00.000001",
    ]);
}

#[test]
// free_pool_call.py: def _row_day(row)
fn row_day_iso_fuzz() {
    let (seed, count) = l18::fuzz();
    let mut rng = l18::fuzz_support::XorShift64Star::new(seed);
    check_row_days((0..count).map(|_| {
        let year = rng.choice(&[1, 1900, 2000, 2020, 2024, 2026, 9999]);
        let date = match rng.below(6) {
            0 => format!("{year:04}-W{:02}-{}", rng.below(55), rng.below(9)),
            1 => format!("{year:04}W{:02}", rng.below(55)),
            2 => format!("{year:04}{:02}{:02}", rng.below(14), rng.below(33)),
            3 => format!("{year:04}-{}-{}", rng.below(13), rng.below(32)),
            _ => format!("{year:04}-{}", rng.choice(&["01-01", "02-29", "12-31"])),
        };
        if rng.below(8) == 0 {
            return date;
        }
        let sep = rng.choice(&["T", "T", "t", " ", "😀", "_", "0"]);
        let clock = rng.choice(&[
            "00", "00:00:00", "23:59:59", "23:59", "0015", "012345", "24:00", "1:2:3",
        ]);
        let fraction = rng.choice(&["", "", ".9", ",1234567", ":5", " ", ".", "\0"]);
        let zone = rng.choice(&[
            "",
            "Z",
            "+02",
            "-0530",
            "+05:30:15",
            "-235959.5",
            "+00:00:00.1",
            "+00:00:00:7",
            "-24:00",
        ]);
        format!("{date}{sep}{clock}{fraction}{zone}")
    }));
}

#[test]
// free_pool_call.py: def usage_today(cfg, machine, day=None)
fn row_day_overflow_precedes_next_ledger() {
    let tmp = Temp(urandom::mkdtemp("pool-day-").expect("mkdtemp"));
    let cfg = parse(CONFIG);
    let dir = s(tmp.0.to_str().unwrap());
    let case = Json::object(vec![
        ("op", s("usage")),
        ("cfg", cfg.clone()),
        ("dir", dir.clone()),
    ]);
    let machine = Json::object(vec![("receipts_dir", dir)]);
    fs::write(
        tmp.0.join(f::LEDGER_NAME),
        r#"{"at":"","time":"0001-01-01T00:00:00+01:00"}"#,
    )
    .unwrap();
    fs::write(tmp.0.join(f::CREDIT_LEDGER_NAME), [0xff]).unwrap();
    assert_eq!(oracle(SCRIPT, &[case]), [usage(&cfg, &machine)]);
}

#[test]
// free_pool_call.py: def main(argv=None)
fn row_day_overflow_budget() {
    let tmp = Temp(urandom::mkdtemp("pool-day-exit-").expect("mkdtemp"));
    let mut case = fixture(&tmp, 0, "cli", &["--budget-only"]);
    let row = r#"{"at":"9999-12-31T23:59:59-01:00"}"#;
    case.set("files", Json::object(vec![(f::LEDGER_NAME, s(row))]));
    compare(vec![case], cli)
}

#[test]
// free_pool_call.py: def usage_today(cfg, machine, day=None)
fn ledgers_and_configuration() {
    let tmp = Temp(urandom::mkdtemp("pool-files-").expect("mkdtemp"));
    let mut cases = Vec::new();
    for (ix, routing) in [
        CONFIG,
        "{",
        r#"{"models":{"x":{"group":"wrong"}},"groups":{},"routes":{}}"#,
        r#"{"models":{},"groups":{},"routes":{"bad":["missing"]}}"#,
    ]
    .iter()
    .enumerate()
    {
        let mut c = fixture(
            &tmp,
            ix,
            "files",
            &[
                "--model",
                "a",
                "--file",
                "{dir}/extra.txt",
                "--prompt-file",
                "{dir}/prompt.txt",
                "--source",
                "code",
                "--lane",
                "test",
                "--repo",
                "example/AGIW-Suite",
            ],
        );
        let mut files = at(&c, "files").clone();
        let legacy = concat!(
            "{\"utc_day\":\"2024-01-01\",\"kind\":\"reservation\",\"reservation_id\":\"old\",\"est_tokens\":2000,\"model\":\"a\"}\n",
            "{\"utc_day\":\"2024-01-01\",\"kind\":\"reservation\",\"reservation_id\":\"open\",\"est_tokens\":47,\"model\":\"b\"}\n",
            "{\"utc_day\":\"2024-01-01\",\"kind\":\"usage\",\"reservation_id\":\"old\",\"total_tokens\":5,\"model\":\"a\"}\n",
            "{\"utc_day\":\"2024-01-01\",\"response_id\":\"id\",\"tokens\":33,\"model\":\"a\"}\n",
            "{\"utc_day\":\"2024-01-01\",\"response_id\":\"id\",\"tokens\":40,\"model\":\"c\",\"payer\":\"developer\"}\n",
            "{\"at\":\"2024-01-01T23:50:00Z\",\"tokens\":98,\"bucket\":\"x\",\"group\":\"large\"}\n",
            "{\"time\":\"2024-01-01T00:50:00+0200\",\"tokens\":900,\"model\":\"a\"}\n"
        );
        files.set(
            "legacy",
            if ix == 0 {
                s(legacy)
            } else {
                s(format!("bad\n[]\n{legacy}"))
            },
        );
        files.set("free-pool-disabled.json",s(r#"{"expired":{"utc_day":"2023-12-31"},"d-2024-01-01":{"utc_day":"2024-01-01"},"other":true}"#));
        c.set("files", files);
        c.set("cfg", parse(CONFIG));
        c.set("routing", s(routing));
        cases.push(c);
    }
    compare(cases, state)
}

#[test]
// free_pool_call.py: def usage_today(cfg, machine, day=None)
fn nan_reservation_ids_cancel() {
    let tmp = Temp(urandom::mkdtemp("pool-nan-").expect("mkdtemp"));
    let cfg = parse(CONFIG);
    let dir = s(tmp.0.to_str().unwrap());
    let case = Json::object(vec![
        ("op", s("usage")),
        ("cfg", cfg.clone()),
        ("dir", dir.clone()),
    ]);
    let machine = Json::object(vec![("receipts_dir", dir)]);
    let reserved = r#"{"utc_day":"2024-01-01","kind":"reservation","response_id":"held","reservation_id":NaN,"est_tokens":200,"model":"a"}"#;
    let settled = r#"{"utc_day":"2024-01-01","response_id":"paid","reservation_id":NaN,"tokens":10,"model":"a"}"#;
    for (own, credit) in [
        ([reserved, settled].join("\n"), ""),
        ([settled, reserved].join("\n"), ""),
        (reserved.to_owned(), settled),
    ] {
        fs::write(tmp.0.join(f::LEDGER_NAME), own).unwrap();
        fs::write(tmp.0.join(f::CREDIT_LEDGER_NAME), credit).unwrap();
        let actual = usage(&cfg, &machine);
        assert_eq!(actual, ok(parse(r#"[{"official_1M":10},{}]"#)));
        assert_eq!(oracle(SCRIPT, std::slice::from_ref(&case)), [actual]);
    }
}

#[test]
// free_pool_call.py: def usage_today(cfg, machine, day=None)
fn ledger_errors_follow_row_order() {
    let tmp = Temp(urandom::mkdtemp("pool-order-").expect("mkdtemp"));
    let cfg = parse(CONFIG);
    let list = r#"{"utc_day":"2024-01-01","reservation_id":[1],"response_id":{"x":1}}"#;
    let dict = r#"{"utc_day":"2024-01-01","response_id":{"x":1}}"#;
    let concat = r#"{"utc_day":"2024-01-01","kind":"reservation","response_id":1}"#;
    let number = r#"{"utc_day":"2024-01-01","response_id":1}"#;
    let duplicate = r#"{"utc_day":"2024-01-01","response_id":1,"tokens":Infinity}"#;
    let mut rows = vec![
        vec![list, concat],
        vec![dict, concat],
        vec![concat, list],
        vec![number, dict],
        vec![number, duplicate, concat],
        vec![duplicate, number, list],
        vec![duplicate, concat],
    ];
    let (mut seed, count) = l18::fuzz();
    let choices = [list, dict, concat, number, duplicate];
    for _ in 0..count {
        let mut pick = || choices[l18::next(&mut seed) as usize % choices.len()];
        rows.push(vec![pick(), pick(), pick(), concat]);
    }
    let cases: Vec<_> = rows
        .into_iter()
        .enumerate()
        .map(|(i, rows)| {
            let dir = tmp.0.join(i.to_string());
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join(f::LEDGER_NAME), rows.join("\n")).unwrap();
            if i % 2 == 0 {
                fs::write(dir.join(f::CREDIT_LEDGER_NAME), [0xff]).unwrap();
            }
            Json::object(vec![
                ("op", s("usage")),
                ("cfg", cfg.clone()),
                ("dir", s(dir.to_str().unwrap())),
            ])
        })
        .collect();
    compare(cases, |case| {
        let machine = Json::object(vec![("receipts_dir", at(case, "dir").clone())]);
        let failure = match std::thread::scope(|scope| scope.spawn(|| usage(&cfg, &machine)).join())
        {
            Ok(outcome) => return outcome,
            Err(failure) => failure,
        };
        let error = failure
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| failure.downcast_ref::<&str>().copied())
            .unwrap();
        let (code, message) = error.split_once(": ").unwrap();
        Array(vec![Array(vec![s(code), s(message)]), s(""), s("")])
    });
}

#[test]
// free_pool_call.py: def usage_today(cfg, machine, day=None)
fn numeric_and_text_response_ids_are_distinct() {
    let tmp = Temp(urandom::mkdtemp("pool-ids-").expect("mkdtemp"));
    let cfg = parse(CONFIG);
    let dir = s(tmp.0.to_str().unwrap());
    let case = Json::object(vec![
        ("op", s("usage")),
        ("cfg", cfg.clone()),
        ("dir", dir.clone()),
    ]);
    let machine = Json::object(vec![("receipts_dir", dir)]);
    let numeric = r#"{"utc_day":"2024-01-01","response_id":1,"tokens":10,"model":"a"}"#;
    let textual = r#"{"utc_day":"2024-01-01","response_id":"1","tokens":50,"model":"a"}"#;
    for rows in [[numeric, textual], [textual, numeric]] {
        fs::write(tmp.0.join(f::LEDGER_NAME), rows.join("\n")).unwrap();
        let failure = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let _ = f::usage_today(&cfg, &machine, DAY);
                })
                .join()
        })
        .expect_err("numeric response id must panic");
        let (code, message) = failure
            .downcast_ref::<String>()
            .unwrap()
            .split_once(": ")
            .unwrap();
        assert_eq!(code, "ATTRIBUTEERROR");
        let actual = Array(vec![Array(vec![s(code), s(message)]), s(""), s("")]);
        assert_eq!(oracle(SCRIPT, std::slice::from_ref(&case)), [actual]);
    }
}

// free_pool_call.py: def load_api_key(machine=None)
fn credentials(c: &Json) -> Json {
    let environment = f::PrivateFile::Present {
        regular: true,
        owner: true,
        mode: 0o600,
        contents: text(at(c, "assignment")),
    };
    let input = f::Credentials {
        environment,
        free_key: if at(c, "free").truthy() {
            "fixture"
        } else {
            ""
        },
        paid_present: at(c, "paid").truthy(),
        ..Default::default()
    };
    Array(vec![
        result(f::read_env_file(environment, false).map(|v| Bool(!v.is_empty()))),
        result(f::free_pool_key(&input).map(|v| Bool(v.is_some()))),
        result(f::load_api_key(&input).map(|v| Bool(v.is_some()))),
    ])
}

#[test]
// free_pool_call.py: def load_api_key(machine=None)
fn injected_availability() {
    let mut cases = Vec::new();
    for assignment in [
        "",
        "ignored",
        "export OPENAI_FREE_POOL_API_KEY='fixture'",
        "OPENAI_API_KEY = \"\"",
        "OPENAI_FREE_POOL_API_KEY= \nOPENAI_API_KEY=fixture",
    ] {
        for free in [true, false] {
            for paid in [true, false] {
                cases.push(Json::object(vec![
                    ("op", s("credentials")),
                    ("assignment", s(assignment)),
                    ("free", Bool(free)),
                    ("paid", Bool(paid)),
                ]));
            }
        }
    }
    compare(cases, credentials)
}

// free_pool_call.py: def call(cfg, machine, req)
fn invoke(case: &Json, call: impl FnOnce() -> f::Outcome<Json> + Send) -> Json {
    if get(case, "deep").truthy() {
        let exception = recursion::exception(|| {
            let _ = call();
        });
        Array(vec![Array(exception.into()), s(""), s("")])
    } else {
        result(call())
    }
}

// free_pool_call.py: def call(cfg, machine, req)
fn direct(c: &Json) -> Json {
    let (dir, argv) = prepare(c);
    let root = dir.to_str().unwrap();
    let path = dir.join("routing.json");
    let machine_path = dir.join("machine.json");
    let cfg = f::load_routing(&path).unwrap();
    let machine = f::load_machine(&cfg, &machine_path, root, Some(dir)).unwrap();
    let settings = f::Settings {
        prog: "free_pool_call.py",
        columns: Some("80"),
        here: root,
        home: Some(dir),
        routing: &path,
        machine: &machine_path,
    };
    let kinds = f::load_routing_kinds(&path);
    let mut args = f::parse_args(&argv, settings.prog, settings.columns, &kinds).unwrap();
    let prompt = text(at(&args, "prompt")).to_owned();
    let req = f::request(&cfg, &args, &prompt, &parse(r#"{"project":"nisi"}"#)).unwrap();
    args.set("record", strings(&["a", "12"]));
    let mut rt = Transport {
        c,
        trace: Vec::new(),
    };
    let reserved = result(
        f::reserve(&cfg, &machine, &req, &rt).map(|r| Array(vec![s(&r.key), r.route, s(&r.id)])),
    );
    let reservation = f::Reservation {
        key: "a".into(),
        id: "sample".into(),
        route: parse(r#"[{"model":"a","chosen":true}]"#),
    };
    let pair = |(code, data): (u8, Json)| Array(vec![int(code.into()), data]);
    let response = result(
        f::record_response(&cfg, &machine, &req, reservation, at(c, "response"), || NOW).map(pair),
    );
    let send = invoke(c, || {
        f::post(&machine, "a", &prompt, 500, 120.0, &s("low"), &mut rt)
    });
    let called = invoke(c, || f::call(&cfg, &machine, &req, &mut rt).map(pair));
    let external = written(f::write(
        &f::record_external(&cfg, &machine, &args, NOW).unwrap(),
    ));
    let budget =
        f::parse_args(&["--budget-only"], settings.prog, settings.columns, &kinds).unwrap();
    let ran = stream(f::run(budget, &settings, &mut rt).unwrap(), true);
    Array(vec![
        reserved,
        response,
        send,
        called,
        external,
        ran,
        Array(rt.trace),
        files_after(dir),
    ])
}

#[test]
// free_pool_call.py: def call(cfg, machine, req)
fn injected_calls() {
    let tmp = Temp(urandom::mkdtemp("pool-call-").expect("mkdtemp"));
    let mut cases = Vec::new();
    for (ix, status) in [
        200, 200, 200, 200, 200, 400, 400, 429, 503, 200, 402, 307, 404, -1, -2, -3, 200, 200, 400,
        402,
    ]
    .into_iter()
    .enumerate()
    {
        let mut c = fixture(
            &tmp,
            ix,
            "call",
            &[
                "--model", "a", "--prompt", "π", "--source", "code", "--lane", "test",
            ],
        );
        c.set("status", int(status));
        let answer = if ix >= 18 {
            ""
        } else if ix == 17 {
            r#"{"model":"a","billing":{"payer":"openai"},"id":"\ud800","output":[{"content":[{"type":"text","text":"\udc80"}]}]}"#
        } else {
            REPLIES[ix % REPLIES.len()]
        };
        c.set("answer", s(answer));
        c.set("response", parse(REPLIES[ix % 5]));
        c.set("availability", Bool(ix != 16));
        cases.push(c);
    }
    compare(cases, direct);
}

// free_pool_call.py: def _read_private_key_file(path)
fn private(c: &Json) -> Json {
    let enabled = |name| at(c, name).truthy();
    let mode = match at(c, "mode") {
        Json::Integer(v) => v.parse::<i32>().unwrap(),
        _ => panic!("mode"),
    };
    let file = match mode {
        -1 => f::PrivateFile::Missing,
        -2 => f::PrivateFile::Unreadable,
        _ => f::PrivateFile::Present {
            regular: enabled("regular"),
            owner: enabled("owner"),
            mode: mode as u32,
            contents: "fixture",
        },
    };
    Array(vec![result(
        f::read_private_key_file(file, enabled("windows")).map(|v| Bool(!v.is_empty())),
    )])
}

#[test]
// free_pool_call.py: def _read_private_key_file(path)
fn injected_file_metadata() {
    let mut cases = Vec::new();
    for mode in [-1, -2, 0o600, 0o644] {
        for mask in 0..8 {
            cases.push(Json::object(vec![
                ("op", s("private")),
                ("mode", int(mode)),
                ("regular", Bool(mask & 1 != 0)),
                ("owner", Bool(mask & 2 != 0)),
                ("windows", Bool(mask & 4 != 0)),
            ]));
        }
    }
    compare(cases, private)
}

#[test]
// free_pool_call.py: def _read_private_key_file(path)
fn private_file_open_does_not_follow_symlinks() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let tmp = Temp(urandom::mkdtemp("pool-nofollow-").expect("mkdtemp"));
    let target = tmp.0.join("regular");
    fs::write(&target, "fixture").unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
    symlink("regular", tmp.0.join("link")).unwrap();
    let invalid = tmp.0.join("invalid-utf8");
    fs::write(&invalid, b"fixture\xff").unwrap();
    fs::set_permissions(&invalid, fs::Permissions::from_mode(0o600)).unwrap();
    let parent = fs::File::open(&tmp.0).unwrap();
    let cases = ["regular", "link", "missing", "invalid-utf8"].map(|name| {
        Json::object(vec![
            ("op", s("private")),
            ("path", s(tmp.0.join(name).to_str().unwrap())),
        ])
    });
    compare(cases.into(), |case| {
        let name = Path::new(text(at(case, "path"))).file_name().unwrap();
        let mut storage = String::new();
        let file = f::PrivateFile::open_at(&parent, name, &mut storage);
        let read = f::read_private_key_file(file, false);
        if name == "invalid-utf8" {
            let error = read.as_ref().unwrap_err();
            assert_eq!(error.code, "INPUT_UNAVAILABLE");
            assert_eq!(error.exit_code, 2);
            assert_eq!(
                error.detail,
                Json::object(vec![("error", s("UnicodeDecodeError"))])
            );
        }
        Array(vec![result(read.map(|v| Bool(!v.is_empty())))])
    })
}

#[test]
// free_pool_call.py: def check_text(text)
fn surrogate_text_and_dates() {
    let (mut seed, count) = l18::fuzz();
    let mut cases = Vec::new();
    for i in 0..count + 5 {
        let code = 0xd800 + l18::next(&mut seed) % 2048;
        let lone = parse(&format!(r#""\u{code:04x}""#));
        let sep = lone.as_pystr().expect("lone surrogate");
        let value = match i {
            0 => json::PyStr::from("x".repeat(399_999)) + sep,
            1 => json::PyStr::from("x".repeat(400_000)) + sep,
            2 => json::PyStr::from("https://linear.app") + sep,
            3 => (json::PyStr::from("INFO") + sep + "\n").repeat(5),
            4 => sep.clone() + "token=aaaaaaaaaaaaaaaa",
            _ => sep.repeat((l18::next(&mut seed) % 128 + 1) as usize),
        };
        cases.push(Json::object(vec![
            ("op", s("text")),
            ("t", Json::string(value)),
            (
                "row",
                Json::object(vec![(
                    "at",
                    Json::String(json::PyStr::from("2024-01-01") + sep + "23:59:59-01:00"),
                )]),
            ),
        ]));
    }
    compare(cases, |c| {
        Array(vec![
            done(f::check_text(at(c, "t").as_pystr().expect("string"))),
            result(f::row_day(at(c, "row"))),
        ])
    })
}

#[test]
// free_pool_call.py: def post(machine, model_id, prompt, max_out, timeout, effort=None)
fn deep_http_error_before_credit_check() {
    let tmp = Temp(urandom::mkdtemp("pool-deep-").expect("mkdtemp"));
    let mut cases = Vec::new();
    for status in [402, 200] {
        for body in recursion::documents() {
            let mut case = fixture(
                &tmp,
                cases.len(),
                "call",
                &[
                    "--model", "a", "--prompt", "π", "--source", "code", "--lane", "test",
                ],
            );
            case.set("status", int(status));
            case.set("answer", Json::string(body));
            case.set("response", parse(REPLIES[0]));
            case.set("deep", Bool(true));
            cases.push(case);
        }
    }
    compare(cases, direct);
}

// free_pool_call.py: def _read_prompt(args)
fn prompt_result(args: &Json) -> Json {
    result(
        f::read_prompt(args).map(|(names, prompt)| {
            Array(vec![Array(names.into_iter().map(s).collect()), s(prompt)])
        }),
    )
}

// free_pool_call.py: def usage_today(cfg, machine, day=None)
fn surrogate_fields(c: &Json) -> Json {
    let cfg = at(c, "cfg");
    let args = at(c, "args");
    let req = at(c, "req");
    let state = at(c, "state");
    let machine = at(c, "machine");
    let root = text(at(c, "dir"));
    let path = Path::new(root).join("machine.json");
    let key = at(req, "model").as_pystr().unwrap();
    let entry = at(at(cfg, "models"), key);
    let group = at(entry, "group").as_pystr().unwrap();
    let alias = &array(at(at(at(cfg, "groups"), group), "legacy_names"))[0];
    let mut unknown_kind = req.clone();
    unknown_kind.set("kind", alias.clone());
    let mut bad_price = cfg.clone();
    let mut model = entry.clone();
    model.set("price_usd_per_1m", Array(vec![s(key), int(3)]));
    bad_price.set("models", Json::Object(vec![(key.clone(), model)]));
    let mut bad_ceiling = cfg.clone();
    bad_ceiling.set(
        "groups",
        Json::Object(vec![(
            group.clone(),
            Json::object(vec![("fleet_ceiling", s(key))]),
        )]),
    );
    let mut bad_margin = cfg.clone();
    bad_margin.set("limits", Json::object(vec![("near_cap_margin", s(key))]));
    let mut bad_caps = cfg.clone();
    bad_caps.set(
        "limits",
        Json::object(vec![(
            "default_request_caps",
            Json::object(vec![("max_output_tokens", s(key))]),
        )]),
    );
    let bad_fleet = Json::object(vec![(
        "fleet",
        Json::object(vec![("default_share", s(key))]),
    )]);
    Array(vec![
        result(f::load_routing(&Path::new(root).join("routing.json"))),
        result(f::load_machine(cfg, &path, root, Some(Path::new(root)))),
        ok(s(f::normalize_group(cfg, alias.as_pystr().unwrap()))),
        ok(Array(f::pools(cfg, group).into_iter().map(s).collect())),
        ok(s(f::classify_group(cfg, key))),
        usage(cfg, machine),
        result(f::budget_report(cfg, machine, DAY)),
        result(f::request(cfg, args, "example", &Null)),
        result(f::request(cfg, args, key, &Null)),
        done(f::gate(&[key], Some(key), args)),
        done(f::check_name(key.clone() + ".log")),
        done(f::check_name(key.clone() + ".txt")),
        done(f::check_real_call(args, req)),
        prompt_result(args),
        prompt_result(at(c, "file_args")),
        ok(Bool(f::served_ok(entry, key))),
        result(f::resolve_model(cfg, key).map(s)),
        route(f::plan(cfg, req, state, DAY)),
        route(f::plan(cfg, &unknown_kind, state, DAY)),
        result(f::request_caps(&bad_caps, key).map(|(a, b)| Array(vec![int(a), int(b)]))),
        result(f::size_or_budget_reason(&bad_margin, key, req, state).map(|v| v.map_or(Null, s))),
        result(f::load_machine(
            &bad_fleet,
            &path,
            root,
            Some(Path::new(root)),
        )),
        result(f::worst_cost(&bad_price, key, 2, 3).map(Float)),
        result(f::size_or_budget_reason(&bad_ceiling, key, req, state).map(|v| v.map_or(Null, s))),
    ])
}

#[test]
// free_pool_call.py: def normalize_group(cfg, name)
fn surrogate_groups_tags_and_model_ids() {
    let tmp = Temp(urandom::mkdtemp("pool-fields-").expect("mkdtemp"));
    let (mut seed, count) = l18::fuzz();
    let mut cases = Vec::new();
    for i in 0..count + 2 {
        let code = match i {
            0 => 0xd800,
            1 => 0xdc80,
            _ => 0xd800 + l18::next(&mut seed) % 2048,
        };
        let replace = |value: &str| parse(&value.replace("LONE", &format!(r#"\u{code:04x}"#)));
        let dir = tmp.0.join(i.to_string());
        fs::create_dir(&dir).unwrap();
        let root = dir.to_str().unwrap();
        let cfg = replace(
            r#"{"models":{"idLONE":{"listed_id":"idLONE","enabled":true,"group":"groupLONE"}},"routes":{},"groups":{"groupLONE":{"legacy_names":["aliasLONE"],"counts_toward":"sharedLONE","fleet_ceiling":3000},"sharedLONE":{"fleet_ceiling":3000}}}"#,
        );
        fs::write(dir.join("routing.json"), f::write(&cfg)).unwrap();
        fs::write(dir.join("machine.json"),f::write(&replace(r#"{"machine_id":"testLONE","receipts_dir":"logsLONE","disabled_file":"fileLONE","extra_ledgers":["extraLONE"]}"#))).unwrap();
        let row = replace(
            r#"{"utc_day":"2024-01-01","resolved":"IDLONE-2024-01-01","model":"other","group":"aliasLONE","tokens":23,"payer":"developer"}"#,
        );
        fs::write(dir.join(f::LEDGER_NAME), f::write(&row)).unwrap();
        let mut args = replace(
            r#"{"source":"  labelLONE ","lane":"laneLONE","kind":"kindLONE","model":"idLONE","hard":false,"no_reroute":false,"max_output":null,"timeout":20,"repo":"ownerLONE/nisi","existing_public":"","destined_public":"","prompt_file":null,"prompt_path":null,"prompt":"directLONE","file":[]}"#,
        );
        let mut file_args = args.clone();
        let mut file = json::PyStr::from(root) + "/missing";
        file.push_codepoint(code as u32);
        if i % 2 == 0 {
            file_args.set("prompt_file", s(file));
        } else {
            file_args.set("file", Array(vec![s(file)]));
        }
        if i % 3 == 2 {
            args.set("kind", Null);
        }
        cases.push(Json::object(vec![
            ("op",s("surrogate_fields")),
            ("dir",s(root)),
            ("cfg",cfg),
            ("args",args),
            ("file_args",file_args),
            ("req",replace(r#"{"model":"idLONE","kind":null,"max_out":10,"est_in":6,"source":"labelLONE","lane":"laneLONE","project":"nisi","prompt":"textLONE"}"#)),
            ("state",parse(r#"{"share":1,"spent_usd":0,"used":{},"disabled":{},"billed":{}}"#)),
            ("machine",Json::object(vec![("receipts_dir",s(root)),("machine_id",s("fixture")),("share",int(1))])),
        ]));
    }
    compare(cases, surrogate_fields);
}

#[test]
// free_pool_call.py: def run(argv=None)
fn task_and_cli_kinds_both_reach_gate() {
    let tmp = Temp(urandom::mkdtemp("pool-kind-").unwrap());
    for (i, (kind, flag)) in [
        ("security_review", None),
        ("Security", Some("docs")),
        ("docs", Some("security")),
    ]
    .into_iter()
    .enumerate()
    {
        let mut args = vec![
            "--dry-run",
            "--task-json",
            "{dir}/task.json",
            "--max-output",
            "0",
        ];
        if let Some(k) = flag {
            args.extend(["--kind", k]);
        }
        let mut case = fixture(&tmp, i, "cli", &args);
        let task = s(format!(r#"{{"kind":"{kind}"}}"#));
        case.set("files", Json::object(vec![("task.json", task)]));
        compare(vec![case], |c| {
            let actual = cli(c);
            assert_eq!(array(&array(&array(&actual)[1])[0])[1], int(8));
            actual
        });
    }
}

#[test]
// free_pool_call.py: def gate(names, text, meta)
fn secret_receipt_metadata_is_screened() {
    let secret = "sk-proj-AAAAAAAAAAAAAAAAAAAAAAAA";
    let prompt = "Fix the bug: def add(a, b): return a - b";
    let safe =
        parse(r#"{"source":"code","lane":"unit-test","kind":"docs_text","project":"agiw-suite"}"#);
    assert!(f::gate(&["prompt.txt"], Some(prompt), &safe).is_ok());
    for key in ["source", "lane"] {
        let mut meta = safe.clone();
        meta.set(key, s(secret));
        let err = f::gate(&["prompt.txt"], Some(prompt), &meta).unwrap_err();
        assert_eq!(err.code, "SECRET_VALUE_REFUSED");
    }
}
