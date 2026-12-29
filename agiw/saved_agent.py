"""Ask the saved OpenAI agent named in saved_agent.json one question about a public repository."""

from __future__ import annotations

import http.client
import json
import os
import re
import socket
import sys
import time
from collections.abc import Callable, Iterable, Iterator
from pathlib import Path

from . import free_pool_call, windows_worker

CONFIG_FILE = "~/.config/agiw/saved_agent.json"
CONFIG_ENV = "AGIW_SAVED_AGENT_CONFIG"
CONFIG_PATTERNS = {
    "agent_id": r"agent_[A-Za-z0-9]+",
    "openai_project": r"proj_[A-Za-z0-9]+",
    "openai_org": r"org-[A-Za-z0-9]+",
    "repository": r"[A-Za-z0-9-]+/[A-Za-z0-9._-]+",
    "key": r"\S+",
}
USAGE = 'usage: agiw-helper "question"  |  agiw-helper --check'
PREFERRED_MODEL = "gpt-6.3-astra"
AVAILABLE_MODEL = "gpt-6.2-astra"
SPEND_CAP_USD = 1.00
TIMEOUT_SECONDS = 300
STREAM_TIMEOUT_SECONDS = 1800
USAGE_READS = 10
LONG_CONTEXT_TOKENS = 272_000
STANDARD_USD_PER_MILLION = (8.00, 0.40, 40.00)
LONG_USD_PER_MILLION = (16.00, 0.80, 60.00)
COMPLETED = "agent.session.turn.completed"
FINAL_EVENTS = {
    COMPLETED,
    "agent.session.turn.failed",
    "agent.session.turn.cancelled",
    "agent.session.failed",
    "agent.session.budget_reached",
    "agent.session.environment.failed",
}


def load_config() -> dict[str, str]:
    """Return the validated fields of saved_agent.json."""
    path = Path(os.environ.get(CONFIG_ENV) or CONFIG_FILE).expanduser()
    config = json.loads(path.read_text(encoding="utf-8"))
    for field, pattern in CONFIG_PATTERNS.items():
        if not re.fullmatch(pattern, config[field]):
            sys.exit(f"agiw-helper: {field} in {path} is not valid")
    return config


def openai_headers(config: dict[str, str]) -> dict[str, str]:
    """Return the request headers, with the key read from its Keychain item or private file."""
    key = config["key"]
    source = key if key.startswith(windows_worker.KEYCHAIN_PREFIX) else str(Path(key).expanduser())
    return {
        "Authorization": "Bearer " + windows_worker.load_token(source).decode("ascii"),
        "Content-Type": "application/json",
        "OpenAI-Project": config["openai_project"],
        "OpenAI-Organization": config["openai_org"],
        "OpenAI-Beta": "agents=v1",
    }


def send(host: str, method: str, path: str, headers: dict[str, str], body: dict | None = None):
    """Send one HTTPS request and return its response, or exit with the status and error body."""
    connection = http.client.HTTPSConnection(host, timeout=TIMEOUT_SECONDS)
    connection.request(method, path, json.dumps(body) if body else None, headers)
    response = connection.getresponse()
    if response.status >= 300:
        detail = response.read(2000).decode("utf-8", "replace")
        sys.exit(f"agiw-helper: {method} {host}{path} HTTP {response.status} {detail}")
    return response


def openai(headers: dict[str, str], method: str, path: str, body: dict | None = None) -> dict:
    """Return the JSON object from one OpenAI API request."""
    return json.load(send("api.openai.com", method, "/v1/" + path, headers, body))


def require_public_repository(repository: str) -> None:
    """Exit unless GitHub reports the repository as public to a caller without credentials."""
    found = json.load(send("api.github.com", "GET", "/repos/" + repository, {"User-Agent": "agiw-helper"}))
    if found["private"] is not False:
        sys.exit(f"agiw-helper: {repository} is not public")


def select_model(headers: dict[str, str]) -> str:
    """Return the preferred model when the key lists it, otherwise the available one."""
    listed = {model["id"] for model in openai(headers, "GET", "models")["data"]}
    if PREFERRED_MODEL not in listed and AVAILABLE_MODEL not in listed:
        sys.exit("agiw-helper: neither preferred nor available model found in list")
    return PREFERRED_MODEL if PREFERRED_MODEL in listed else AVAILABLE_MODEL


def estimate_usd(usage: dict) -> float:
    """Return the token cost of a session at the published Astra rates."""
    cached = (usage.get("input_tokens_details") or {}).get("cached_tokens") or 0
    long_context = usage["input_tokens"] > LONG_CONTEXT_TOKENS
    rate_input, rate_cached, rate_output = LONG_USD_PER_MILLION if long_context else STANDARD_USD_PER_MILLION
    uncached = usage["input_tokens"] - cached
    return (uncached * rate_input + cached * rate_cached + usage["output_tokens"] * rate_output) / 1_000_000


class StreamDeadlineError(Exception):
    """The overall stream deadline expired."""


def server_sent_events(lines: Iterable[bytes]) -> Iterator[dict]:
    """Yield the JSON payload of each server-sent event."""
    deadline = time.monotonic() + STREAM_TIMEOUT_SECONDS
    data = []
    for line in lines:
        if time.monotonic() >= deadline:
            raise StreamDeadlineError
        text = line.decode("utf-8").rstrip("\r\n")
        if text.startswith("data:"):
            data.append(text[5:].lstrip())
        elif not text and data:
            payload = "\n".join(data)
            data = []
            if payload == "[DONE]":
                return
            yield json.loads(payload)


def consume(events: Iterable[dict], cancel: Callable[[str], None]) -> tuple[str, str | None, str | None]:
    """Return the text, session ID and final event, cancelling once when reported spend reaches the cap."""
    text, session_id, cancelled, over_cap = [], None, False, False
    try:
        for event in events:
            kind, turn, session = event["type"], event.get("turn") or {}, event.get("session") or {}
            session_id = session_id or event.get("session_id") or session.get("id")
            if kind.endswith("output_text.delta"):
                text.append(event["delta"])
            if kind in FINAL_EVENTS and not turn.get("subagent_id"):
                return "".join(text), session_id, kind
            usage = event.get("usage") or turn.get("usage") or session.get("usage")
            if usage and estimate_usd(usage) >= SPEND_CAP_USD:
                over_cap = True
            if session_id and over_cap and not cancelled:
                cancel(session_id)
                cancelled = True
    except (StreamDeadlineError, socket.timeout) as error:
        limit = STREAM_TIMEOUT_SECONDS if isinstance(error, StreamDeadlineError) else TIMEOUT_SECONDS
        message = f"agiw-helper: stream timed out after {limit} seconds"
        if session_id and not cancelled:
            try:
                cancel(session_id)
            except (SystemExit, OSError, http.client.HTTPException) as error:
                sys.exit(f"{message}; cancellation failed: {error}")
        sys.exit(message)
    if session_id and not cancelled:
        message = "agiw-helper: the stream ended without a final event"
        try:
            cancel(session_id)
        except (SystemExit, OSError, http.client.HTTPException) as error:
            sys.exit(f"{message}; cancellation failed: {error}")
        sys.exit(message)
    return "".join(text), session_id, None


def settled_session(headers: dict[str, str], session_id: str) -> dict:
    """Return the session once its usage is reported, or its last reading when usage stays absent."""
    session = openai(headers, "GET", "agents/sessions/" + session_id)
    for _ in range(USAGE_READS - 1):
        if session.get("usage"):
            break
        time.sleep(2)
        session = openai(headers, "GET", "agents/sessions/" + session_id)
    return session


def ask(headers: dict[str, str], agent_id: str, question: str) -> int:
    """Run one session, write its answer to stdout and its receipt to stderr, and return the exit status."""
    body = {
        "agent_id": agent_id,
        "environment": {"type": "none"},
        "input": question,
        "stream": True,
        "spend_control": {"limit": round(SPEND_CAP_USD * 100)},
    }
    stop = {"events": [{"type": "agent.session.input.cancel"}]}
    stream = send("api.openai.com", "POST", "/v1/agents/sessions", headers, body)
    text, session_id, final = consume(
        server_sent_events(stream),
        lambda session: send("api.openai.com", "POST", f"/v1/agents/sessions/{session}/events", headers, stop),
    )
    if session_id is None:
        sys.exit("agiw-helper: the stream ended without a session")
    sys.stdout.write(text + "\n")
    session = settled_session(headers, session_id)
    usage = session.get("usage")
    cost = f"${estimate_usd(usage):.4f}" if usage else "unknown"
    model = (session.get("agent") or {}).get("model")
    sys.stderr.write(f"agiw-helper: {final}, model {model}, session {session_id}, estimated cost {cost}\n")
    return 0 if final == COMPLETED and text.strip() else 1


def main(argv: list[str] | None = None) -> int:
    """Run the agiw-helper command."""
    arguments = sys.argv[1:] if argv is None else argv
    if len(arguments) != 1 or not arguments[0].strip() or (arguments[0][0] == "-" and arguments[0] != "--check"):
        sys.exit(USAGE)
    question = arguments[0]
    config = load_config()
    if question != "--check":
        free_pool_call.gate([], question, {"source": "public"})
    require_public_repository(config["repository"])
    headers = openai_headers(config)
    agent_path = "agents/" + config["agent_id"]
    saved, selected = openai(headers, "GET", agent_path)["model"], select_model(headers)
    if saved not in (PREFERRED_MODEL, AVAILABLE_MODEL):
        sys.exit(f"agiw-helper: the saved agent uses unexpected model {saved}; nothing was sent")
    if question == "--check":
        sys.stdout.write(f"agiw-helper: ready on {selected}; the saved agent uses {saved}\n")
        return 0
    if saved != selected:
        openai(headers, "POST", agent_path, {"model": selected})
        sys.stderr.write(f"agiw-helper: the saved agent moved from {saved} to {selected}\n")
    return ask(headers, config["agent_id"], question)


if __name__ == "__main__":
    sys.exit(main())
