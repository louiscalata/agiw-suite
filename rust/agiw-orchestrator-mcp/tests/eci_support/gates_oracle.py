import test_eci_fast_check_run_check_gates_golden as gates


cases = json.loads(g.CORPUS.with_name("gates.json").read_text(encoding="utf-8"))["cases"]
assert len(cases) == 341


def check(i):
    case = cases[i]
    adapter = gates.adapter
    run = adapter.run
    calls, requests, answers, events, streams = [], [], [], [], []
    stages = []
    trace = dict(requests=requests, answers=answers, stages=stages)

    def capture(base, model, samples, output, **kwargs):
        datasets, = [json.loads(path.read_text(encoding="utf-8")) for path in samples]
        trace["datasets"] = datasets
        return observed(run, calls)(base, model, samples, output, **kwargs)

    def observe_method(method, target):
        @functools.wraps(method)
        def invoke(self, *args, **kwargs):
            calls = []
            try:
                return observed(method.__get__(self), calls)(*args, **kwargs)
            finally:
                call, = calls
                target.append(dict(method=method.__name__, **call))
        return g.mock.patch.object(adapter.OpenAIAdapter, method.__name__, invoke)

    def frozen(module, original, args, kwargs):
        plan, datasets, answer = args
        path = kwargs.pop("checkpoint")
        trace["input"] = copy.deepcopy(dict(plan=plan, datasets=datasets, **kwargs))
        clock = g.ScriptedClock([0], events)
        record = observed(answer, answers)

        def respond(row, *, benchmark, spec):
            events.append(["answer", copy.deepcopy(row), benchmark, copy.deepcopy(spec)])
            return record(row, benchmark=benchmark, spec=spec)

        opened, appended = g.checkpoint_patches(module.fast, {}, events, streams)
        with opened, appended:
            try:
                return original(plan, datasets, respond, checkpoint=path, clock=clock,
                                created_at="2026-11-12T12:00:00+00:00", **kwargs)
            finally:
                trace["clock"] = [v[1] for v in events if v[0] == "clock"]
                trace["runner"] = dict(events=events, streams_closed=[s.closed for s in streams],
                                       checkpoint_lines=path.read_text().splitlines() if path.exists() else None)

    with (
        g.mock.patch.object(adapter, "run", capture),
        observe_method(adapter.OpenAIAdapter.request, requests),
        observe_method(adapter.OpenAIAdapter.discover, stages),
        observe_method(adapter.OpenAIAdapter.loaded_evidence, stages),
        g.mock.patch.object(gates, "_run_frozen", frozen),
    ):
        actual = gates.capture_case(case["input"])
    assert actual == case["expected"], case["name"]
    call, = calls
    base, model, samples, output = call["args"]
    call["args"] = [base, model, [path.name for path in samples], output.name]
    assert call.get("return") == actual.get("return")
    if "raise" in call:
        assert {k: call["raise"][k] for k in ("type", "message")} == actual["exception"]
    return dict(name=case["name"], call=call, trace=trace, files=actual["files"],
                requests=actual["requests"], completion=case["input"]["completion"],
                template=adapter.PROMPT_TEMPLATE)
