import copy
import functools
import test_eci_fast_check_run_check_golden as g


def observed(callback, calls):
    @functools.wraps(callback)
    def invoke(*args, **kwargs):
        call = copy.deepcopy(dict(args=list(args), kwargs=kwargs))
        calls.append(call)
        try:
            value = callback(*args, **kwargs)
        except Exception as exc:
            call["raise"] = dict(type=type(exc).__name__, message=str(exc), attrs=vars(exc).copy())
            raise
        if isinstance(value, g.EvidenceIterationError):
            call["return"] = {"$iter_error_dict": dict(value.items())}
        elif isinstance(value, g.EvidenceMembershipError):
            call["return"] = {"$contains_error_dict": dict(value.items())}
        else:
            call["return"] = copy.deepcopy(value)
        return value
    return invoke


def replay(case):
    traces = []
    original = g.capture_run
    adapter_call = e.adapter_call

    def capture(case, config, module, path):
        calls = []
        traces.append(calls)

        def record(callback, args, spec):
            return adapter_call(observed(callback, calls), args, spec)

        with g.mock.patch.object(module, "adapter_call", record):
            return original(case, config, module, path)

    with g.mock.patch.object(g, "capture_run", capture):
        actual = g.replay_case(case)
    if "expected" in case:
        assert actual == g.expected_for_python(case), case["name"]
    return [[result, g.encode(calls)] for result, calls in zip(actual, traces, strict=True)]
