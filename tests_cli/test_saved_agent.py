import http.client
import io
import json
import random
import socket
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

from agiw import free_pool_call
from agiw import saved_agent as sa

KEY = "fixture-only-key-value-000000000000"
CONFIG = {
    "agent_id": "agent_fixture",
    "openai_project": "proj_fixture",
    "openai_org": "org-fixture",
    "repository": "owner/repository",
    "key": "keychain:fixture",
}


def stream(*events):
    return b"".join(b"data: " + json.dumps(event).encode() + b"\n\n" for event in events)


def usage(input_tokens, output_tokens, cached=0):
    return {
        "input_tokens": input_tokens,
        "output_tokens": output_tokens,
        "input_tokens_details": {"cached_tokens": cached},
    }


ANSWER = stream(
    {"type": "agent.session.created", "session": {"id": "sess_1"}},
    {"type": "agent.output_text.delta", "delta": "Yes"},
    {"type": "agent.session.turn.completed", "turn": {"subagent_id": None}},
)


class Response(io.BytesIO):
    def __init__(self, body, status=200):
        super().__init__(body if isinstance(body, bytes) else json.dumps(body).encode())
        self.status = status


class Service:
    def __init__(self, models=(sa.AVAILABLE_MODEL,), saved=sa.AVAILABLE_MODEL, private=False, answer=ANSWER):
        self.models, self.saved, self.private, self.answer = models, saved, private, answer
        self.requests = []

    def connection(self, host, timeout):
        service = self

        class Connection:
            def request(self, method, path, body, headers):
                self.call = (host, method, path)
                service.requests.append((host, method, path, body and json.loads(body), headers))

            def getresponse(self):
                return service.respond(self.call)

        return Connection()

    def respond(self, call):
        host, method, path = call
        if host == "api.github.com":
            return Response({"private": self.private})
        if path == "/v1/models":
            return Response({"data": [{"id": model} for model in self.models]})
        if path == "/v1/agents/sessions":
            return Response(self.answer)
        if path == "/v1/agents/sessions/sess_1":
            return Response({"usage": usage(1000, 10), "agent": {"model": self.saved}})
        if path == "/v1/agents/sessions/sess_1/events":
            return Response({})
        if method == "POST":
            self.saved = self.requests[-1][3]["model"]
        return Response({"model": self.saved})

    def paths(self, method):
        return [path for _host, used, path, _body, _headers in self.requests if used == method]


class SavedAgentTests(unittest.TestCase):
    def run_main(self, service, *arguments, config=None):
        out, err = io.StringIO(), io.StringIO()
        with TemporaryDirectory() as folder:
            path = Path(folder, "saved_agent.json")
            path.write_text(json.dumps(CONFIG if config is None else config), encoding="utf-8")
            with (
                patch.dict("os.environ", {sa.CONFIG_ENV: str(path)}),
                patch.object(sa.http.client, "HTTPSConnection", service.connection),
                patch.object(sa.windows_worker, "load_token", return_value=KEY.encode()),
                redirect_stdout(out),
                redirect_stderr(err),
            ):
                return sa.main(list(arguments)), out.getvalue(), err.getvalue()

    def test_answer_carries_the_spend_limit_and_never_shows_the_key(self):
        service = Service()
        status, out, err = self.run_main(service, "Is this public?")
        self.assertEqual((status, out), (0, "Yes\n"))
        self.assertIn("estimated cost $0.0084", err)
        self.assertNotIn(KEY, out + err)
        body = next(body for _h, _m, path, body, _a in service.requests if path == "/v1/agents/sessions")
        self.assertEqual(body["spend_control"], {"limit": 100})
        self.assertEqual(service.paths("POST"), ["/v1/agents/sessions"])

    def test_the_key_goes_only_to_openai(self):
        service = Service()
        self.run_main(service, "Is this public?")
        for host, _method, _path, _body, headers in service.requests:
            self.assertEqual("Authorization" in headers, host == "api.openai.com")

    def test_check_changes_nothing(self):
        service = Service(models=(sa.PREFERRED_MODEL,))
        status, out, _err = self.run_main(service, "--check")
        self.assertEqual(status, 0)
        self.assertIn("ready on " + sa.PREFERRED_MODEL, out)
        self.assertEqual(service.paths("POST"), [])

    def test_unlisted_models_refuse_check_and_question_without_posting(self):
        for argument in ("--check", "Is this public?"):
            with self.subTest(argument):
                service = Service(models=("other",), saved=sa.PREFERRED_MODEL)
                with self.assertRaisesRegex(SystemExit, "neither preferred nor available model"):
                    self.run_main(service, argument)
                self.assertEqual(service.paths("POST"), [])

    def test_the_saved_agent_moves_to_the_preferred_model_when_it_is_listed(self):
        service = Service(models=(sa.AVAILABLE_MODEL, sa.PREFERRED_MODEL))
        self.run_main(service, "Is this public?")
        self.assertEqual(service.saved, sa.PREFERRED_MODEL)
        self.assertEqual(service.paths("POST"), ["/v1/agents/agent_fixture", "/v1/agents/sessions"])

    def test_refusals_send_nothing_to_the_agent(self):
        cases = {
            "private repository": Service(private=True),
            "unexpected model": Service(saved="gpt-unexpected"),
        }
        for name, service in cases.items():
            with self.subTest(name), self.assertRaises(SystemExit):
                self.run_main(service, "Is this public?")
            self.assertEqual(service.paths("POST"), [])

    def test_the_content_gate_runs_before_any_request(self):
        for question in ("see https://www.notion" + ".so/page", "token = abcdefghijklmnop1234567890"):
            service = Service()
            with self.subTest(question), self.assertRaises(free_pool_call.Refused):
                self.run_main(service, question)
            self.assertEqual(service.requests, [])

    def test_arguments_and_config_are_refused_before_any_request(self):
        for arguments in ((), ("",), ("one", "two"), ("--unknown",)):
            service = Service()
            with self.subTest(arguments), self.assertRaises(SystemExit):
                self.run_main(service, *arguments)
            self.assertEqual(service.requests, [])
        for field in CONFIG:
            service = Service()
            with self.subTest(field), self.assertRaises(SystemExit):
                self.run_main(service, "--check", config={**CONFIG, field: "not valid/../x"})
            self.assertEqual(service.requests, [])

    def test_a_failed_turn_and_a_truncated_stream_exit_nonzero(self):
        created = {"type": "agent.session.created", "session": {"id": "sess_1"}}
        self.assertEqual(
            self.run_main(Service(answer=stream(created, {"type": "agent.session.turn.failed"})), "Is this public?")[0],
            1,
        )
        with self.assertRaisesRegex(SystemExit, "stream ended without a final event"):
            self.run_main(Service(answer=stream(created)), "Is this public?")
        with self.assertRaises(SystemExit):
            self.run_main(Service(answer=b""), "Is this public?")

    def test_an_http_error_exits_with_its_status(self):
        service = Service()
        service.respond = lambda _call: Response({"error": "fixture"}, status=429)
        with self.assertRaisesRegex(SystemExit, "HTTP 429"):
            self.run_main(service, "--check")

    def test_spend_at_the_cap_cancels_once(self):
        events = [
            {"type": "agent.session.created", "session": {"id": "sess_1"}},
            {"type": "agent.session.usage", "usage": usage(0, 24_999)},
            {"type": "agent.session.usage", "usage": usage(0, 25_000)},
            {"type": "agent.session.usage", "usage": usage(0, 26_000)},
            {"type": "agent.session.turn.completed", "turn": {"subagent_id": "sub_1"}},
            {"type": "agent.session.turn.cancelled"},
        ]
        cancelled = []
        self.assertEqual(sa.consume(events, cancelled.append), ("", "sess_1", "agent.session.turn.cancelled"))
        self.assertEqual(cancelled, ["sess_1"])

    def test_a_cap_reached_before_the_session_is_named_still_cancels_it(self):
        events = [
            {"type": "agent.session.usage", "usage": usage(0, 25_000)},
            {"type": "agent.session.created", "session": {"id": "sess_1"}},
            {"type": "agent.session.turn.cancelled"},
        ]
        cancelled = []
        sa.consume(events, cancelled.append)
        self.assertEqual(cancelled, ["sess_1"])

    def test_completed_turn_at_the_cap_keeps_the_answer(self):
        events = [
            {"type": "agent.output_text.delta", "session_id": "sess_1", "delta": "Yes"},
            {"type": sa.COMPLETED, "turn": {"usage": usage(0, 25_000)}},
        ]
        self.assertEqual(sa.consume(events, self.fail), ("Yes", "sess_1", sa.COMPLETED))

    def test_heartbeats_cannot_extend_the_stream_deadline(self):
        created = {"type": "agent.session.created", "session": {"id": "sess_1"}}
        cap = {"type": "agent.session.usage", "usage": usage(0, 25_000)}

        def lines(events, clock):
            yield from io.BytesIO(stream(*events))
            clock.return_value += 1799
            yield b": heartbeat\n"
            clock.return_value += 1
            yield b": heartbeat\n"
            self.fail("read past deadline")

        for events in ((), (created,), (created, cap)):
            with (
                self.subTest(events),
                patch.object(sa.time, "monotonic", return_value=10) as clock,
                patch.object(sa, "send", side_effect=[lines(events, clock), Response({})]) as send,
            ):
                with self.assertRaisesRegex(SystemExit, "timed out after 1800 seconds"):
                    sa.ask({}, "agent_fixture", "Is this public?")
                self.assertEqual(clock.return_value, 1810)
                self.assertEqual(send.call_count, 2 if events else 1)
                if events:
                    self.assertEqual(send.call_args.args[2], "/v1/agents/sessions/sess_1/events")

    def test_a_stream_that_ends_without_a_final_event_cancels_the_session(self):
        cancelled = []
        created = {"type": "agent.session.created", "session_id": "s"}
        with self.assertRaisesRegex(SystemExit, "agiw-helper: the stream ended without a final event"):
            sa.consume([created], cancelled.append)
        self.assertEqual(cancelled, ["s"])

    def test_unfinished_stream_cancel_failure_keeps_a_clear_message(self):
        created = {"type": "agent.session.created", "session": {"id": "sess_1"}}
        for error in (SystemExit("rejected"), OSError("broken pipe"), http.client.HTTPException("cancel down")):
            with self.subTest(error=type(error).__name__):
                with (
                    patch.object(sa, "send", side_effect=[io.BytesIO(stream(created)), error]),
                    self.assertRaisesRegex(SystemExit, "stream ended without a final event; cancellation failed"),
                ):
                    sa.ask({}, "agent_fixture", "Is this public?")

    def test_a_silent_stream_cancels_the_session(self):
        def lines():
            yield from io.BytesIO(stream({"type": "agent.session.created", "session": {"id": "sess_1"}}))
            raise socket.timeout("timed out")

        with (
            patch.object(sa, "send", side_effect=[lines(), Response({})]) as send,
            self.assertRaisesRegex(SystemExit, "timed out after 300 seconds"),
        ):
            sa.ask({}, "agent_fixture", "Is this public?")
        self.assertEqual(send.call_args.args[2], "/v1/agents/sessions/sess_1/events")

    def test_rejected_cancel_preserves_the_timeout_message(self):
        created = {"type": "agent.session.created", "session": {"id": "sess_1"}}
        answer = io.BytesIO(stream(created) + b": heartbeat\n")
        with (
            patch.object(sa.time, "monotonic", side_effect=[0, 0, 0, 1801]),
            patch.object(sa, "send", side_effect=[answer, SystemExit("rejected")]) as send,
            self.assertRaisesRegex(SystemExit, "timed out.*rejected"),
        ):
            sa.ask({}, "agent_fixture", "Is this public?")
        self.assertEqual(send.call_count, 2)

    def test_cost_uses_cached_and_long_context_rates(self):
        self.assertAlmostEqual(sa.estimate_usd(usage(100_000, 1_000, cached=50_000)), 0.46)
        self.assertAlmostEqual(sa.estimate_usd(usage(272_000, 0)), 2.176)
        self.assertAlmostEqual(sa.estimate_usd(usage(1_000_000, 0)), 16.0)

    def test_random_event_streams_round_trip(self):
        source = random.Random(20261223)
        for _ in range(500):
            events = [
                {"type": "event", "delta": "".join(chr(source.randrange(1, 0xD7FF)) for _ in range(8))}
                for _ in range(source.randrange(6))
            ]
            ending = source.choice((b"\n", b"\r\n"))
            body = stream(*events).replace(b"\n", ending) + b"data: [DONE]" + ending * 2 + stream({"type": "late"})
            self.assertEqual(list(sa.server_sent_events(io.BytesIO(body))), events)


if __name__ == "__main__":
    unittest.main()
