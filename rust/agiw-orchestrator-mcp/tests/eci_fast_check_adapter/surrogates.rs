use super::*;

#[test]
// eci_fast_check_adapter.py: def run(base_url, model_id, sample_files, output_dir, **options)
fn surrogate_benchmarks() {
    let (mut rng, count) = fuzz();
    let mut cases = Vec::new();
    for i in 0..count + 4 {
        let point = match i {
            0 => 0xd800,
            1 => 0xdc80,
            2 => 0xdcff,
            3 => 0xdfff,
            _ => 0xd800 + rng.below(2048) as u32,
        };
        let lone: json::PyStr = [point].into_iter().collect();
        let benchmark = json::PyStr::from("gsm8k") + &lone;
        cases.push(Value::object(vec![
            ("op", s("new")),
            ("model", s(&benchmark)),
        ]));
        let sample = Value::object(vec![
            ("id", s(json::PyStr::from("item:") + &lone)),
            ("question", s("Name the first letter.")),
            ("answer", s(&lone)),
        ]);
        let descriptor = Object(vec![(
            benchmark,
            Value::object(vec![("items", Array(vec![sample]))]),
        )]);
        let input = s(fast::canonical(&descriptor));
        let options = Value::object(vec![
            ("file_size_bytes", num(128)),
            ("available_memory_bytes", num(4096)),
        ]);
        let mut replies = responses(false);
        replies[2] = response(400, &Null);
        replies.extend(responses(false));
        let mut answer = completion("A");
        answer.set(
            "choices",
            Array(vec![Value::object(vec![
                ("message", Value::object(vec![("content", s(&lone))])),
                ("finish_reason", s("stop")),
            ])]),
        );
        replies[5] = response(200, &answer);
        cases.push(Value::object(vec![
            ("op", s("run")),
            ("input", input.clone()),
            ("options", options),
            ("repeat", num(2)),
            ("responses", Array(replies)),
        ]));
        if i < 4 {
            let args = [
                "--base-url",
                URL,
                "--model",
                MODEL,
                "--samples",
                "@sample",
                "--output-dir",
                "@output",
                "--file-size-bytes",
                "128",
                "--available-memory-bytes",
                "0",
            ];
            cases.push(Value::object(vec![
                ("op", s("cli")),
                ("args", Array(args.into_iter().map(s).collect())),
                ("input", input),
                ("responses", Array(responses(false))),
            ]));
        }
    }
    parity(&cases);
}

#[test]
// eci_fast_check_adapter.py: def run(base_url, model_id, sample_files, output_dir, **options)
fn surrogate_paths() {
    let root = Temp::new();
    let blocked = root.0.join("file");
    fs::write(&blocked, b"").unwrap();
    let mut path = agiw_orchestrator_mcp::python_str::fsdecode(blocked.as_os_str());
    path.push_str("/sample-");
    path.push_codepoint(0xdcff);
    let cases = ["sample_path", "output_path"].map(|key| {
        Value::object(vec![
            ("op", s("run")),
            ("input", samples(1)),
            (key, s(&path)),
            (
                "options",
                Value::object(vec![
                    ("file_size_bytes", num(128)),
                    ("available_memory_bytes", num(4096)),
                ]),
            ),
            ("responses", Array(responses(false))),
        ])
    });
    parity(&cases);
}
