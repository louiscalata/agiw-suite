"""Source-bound transfer planning for explicit fleet links."""

import ipaddress
import json
import os
import re
import socket
import sys
import threading
import time
from collections.abc import Callable, Mapping
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from fractions import Fraction
from math import isfinite
from pathlib import Path
from typing import Optional

LINK_KINDS = ("thunderbolt", "ethernet", "wifi")
BLOCKED_ADDRESSES = ("169.254.9.9", "169.254.171.76")
RESERVED_PORTS = {1234, 8080, 8081, 11434, 11435, 4173, 8765, 1235, 1236, 1237, 8767, 18080, 18888}
MAX_CALLBACK_THREADS = 12
CALLBACK_WORKERS = threading.BoundedSemaphore(MAX_CALLBACK_THREADS)
DOCUMENTATION_NETWORKS = tuple(
    ipaddress.ip_network(network) for network in ("192.0.2.0/24", "198.51.100.0/24", "203.0.113.0/24")
)


@dataclass(frozen=True)
class Machine:
    id: str
    role: str
    labels: tuple[str, ...]
    bulk_preference: Optional[str]


@dataclass(frozen=True)
class Link:
    kind: str
    source_ip: str
    target_ip: str
    port: int
    measured_mbps: float
    capped: bool = False
    physical_mbps: Optional[float] = None


@dataclass(frozen=True)
class Pair:
    source: Machine
    target: Machine
    links: tuple[Link, ...]
    blocked: frozenset[str]


def machine_links_path() -> Path:
    override = os.environ.get("AGIW_MACHINE_LINKS")
    if override:
        return Path(override).expanduser()
    if sys.platform == "darwin":
        base = Path.home() / "Library" / "Application Support"
    elif sys.platform == "win32":
        base = Path(os.environ.get("LOCALAPPDATA") or Path.home() / "AppData" / "Local")
    else:
        base = Path(os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config")
    return base / "AGIW" / "fleet" / "machine-links.json"


def _fields(record: object, required: set[str], optional: frozenset[str] = frozenset()) -> None:
    if not isinstance(record, dict) or not required <= record.keys() or record.keys() - required - optional:
        raise ValueError("Invalid machine links fields")


def _list(value: object) -> list:
    if not isinstance(value, list):
        raise ValueError("Expected a machine links list")
    return value


def _labels(record: dict) -> tuple[str, ...]:
    labels = _list(record.get("labels", []))
    if any(not isinstance(label, str) or not label or not label.isprintable() for label in labels):
        raise ValueError("Invalid machine links label")
    return tuple(labels)


def _machine(record: dict) -> Machine:
    _fields(record, {"id", "role"}, {"labels", "bulk_preference"})
    machine_id, role = record["id"], record["role"]
    if not isinstance(machine_id, str) or not re.fullmatch(r"[a-z0-9][a-z0-9_-]{0,63}", machine_id):
        raise ValueError("Invalid machine ID")
    if role not in ("standard", "gpu-heavy"):
        raise ValueError("Invalid machine role")
    preference = "ethernet" if role == "gpu-heavy" else None
    if record.get("bulk_preference", preference) != preference:
        raise ValueError("Invalid bulk preference for machine role")
    return Machine(machine_id, role, _labels(record), preference)


def _blocked(kind: str, source: object, target: object, labels: tuple[str, ...] = ()) -> bool:
    if kind == "blocked" or source in BLOCKED_ADDRESSES or target in BLOCKED_ADDRESSES:
        return True
    label = " ".join(labels).lower()
    return (
        "kvm" in label
        or bool(re.search(r"(?<![0-9])100[\W_]*base[\W_]*tx", label))
        or ("usb" in label and bool(re.search(r"(?<![0-9])100[\W_]*mbps\b", label)))
    )


def _ipv4(value: object) -> str:
    try:
        if isinstance(value, str):
            address = ipaddress.IPv4Address(value)
            documentation = _is_documentation_address(address)
            if str(address) == value and not (
                address.is_unspecified or address.is_multicast or (address.is_reserved and not documentation)
            ):
                return value
    except ValueError:
        pass
    raise ValueError("Expected a literal unicast IPv4 link address")


def _is_documentation_address(address: ipaddress.IPv4Address) -> bool:
    return any(address in network for network in DOCUMENTATION_NETWORKS)


def _is_documentation_link(link: Link) -> bool:
    source = ipaddress.IPv4Address(_ipv4(link.source_ip))
    target = ipaddress.IPv4Address(_ipv4(link.target_ip))
    return _is_documentation_address(source) or _is_documentation_address(target)


def _reject_documentation_link(link: Link) -> None:
    if _is_documentation_link(link):
        raise ValueError("Documentation-only machine link address")


def _port(value: object) -> int:
    if type(value) is not int or not 1 <= value <= 65535 or value in RESERVED_PORTS:
        raise ValueError("Invalid or reserved link service port")
    return value


def _valid_timeout(value: object) -> bool:
    if type(value) not in (int, float) or value <= 0:
        return False
    if type(value) is int:
        return value <= threading.TIMEOUT_MAX
    return isfinite(value) and value <= threading.TIMEOUT_MAX


def _rate(value: object) -> float:
    if type(value) not in (int, float) or value <= 0 or (isinstance(value, float) and not isfinite(value)):
        raise ValueError("Expected positive finite Mbps")
    return value


def _link(record: dict) -> tuple[str, Optional[Link]]:
    _fields(
        record,
        {"kind"},
        {"source_ip", "target_ip", "port", "measured_mbps", "labels", "capped", "physical_mbps"},
    )
    kind, source, target = record["kind"], record.get("source_ip"), record.get("target_ip")
    if kind not in (*LINK_KINDS, "blocked"):
        raise ValueError("Invalid link kind")
    labels = _labels(record)
    capped = record.get("capped", False)
    if type(capped) is not bool:
        raise ValueError("Invalid link cap flag")
    physical = _rate(record["physical_mbps"]) if "physical_mbps" in record else None
    if "port" in record:
        _port(record["port"])
    if "measured_mbps" in record:
        _rate(record["measured_mbps"])
    if _blocked(kind, source, target, labels):
        return kind, None
    return kind, Link(
        kind,
        _ipv4(source),
        _ipv4(target),
        _port(record.get("port")),
        _rate(record.get("measured_mbps")),
        capped,
        physical,
    )


def _pair(record: dict, machines: dict[str, Machine]) -> Pair:
    _fields(record, {"source", "target", "links"})
    source, target = record["source"], record["target"]
    if not all(isinstance(value, str) and value in machines for value in (source, target)) or source == target:
        raise ValueError("Expected two distinct registered machines")
    links = {}
    blocked = set()
    for entry in _list(record["links"]):
        kind, link = _link(entry)
        if kind in links or kind in blocked:
            raise ValueError("Duplicate link kind for pair")
        if link is None:
            blocked.add(kind)
        else:
            links[kind] = link
    return Pair(
        machines[source],
        machines[target],
        tuple(links[kind] for kind in LINK_KINDS if kind in links),
        frozenset(blocked),
    )


def _unique_fields(items: list) -> dict:
    record = dict(items)
    if len(record) != len(items):
        raise ValueError("Duplicate machine links field")
    return record


def load_machine_links(path: Optional[Path] = None) -> dict[tuple[str, str], Pair]:
    """Read a local version-1 table indexed by ordered (source, target) machine IDs."""
    try:
        with (Path(path) if path is not None else machine_links_path()).open(encoding="utf-8") as stream:
            doc = json.load(stream, object_pairs_hook=_unique_fields)
    except (UnicodeError, json.JSONDecodeError):
        raise ValueError("Invalid machine links JSON") from None
    _fields(doc, {"version", "machines", "pairs"})
    if type(doc["version"]) is not int or doc["version"] != 1:
        raise ValueError("Unsupported machine links version")

    machines = {}
    for record in _list(doc["machines"]):
        machine = _machine(record)
        if machine.id in machines:
            raise ValueError("Duplicate machine ID")
        machines[machine.id] = machine

    pairs = {}
    for record in _list(doc["pairs"]):
        pair = _pair(record, machines)
        key = (pair.source.id, pair.target.id)
        if key in pairs:
            raise ValueError("Duplicate machine pair")
        pairs[key] = pair
    return pairs


def open_stream(link: Link, *, timeout: float = 2.0) -> socket.socket:
    """Connect to the configured service from the named local interface address."""
    if (
        link.kind not in LINK_KINDS
        or link.source_ip in BLOCKED_ADDRESSES
        or link.target_ip in BLOCKED_ADDRESSES
        or _blocked(link.kind, link.source_ip, link.target_ip)
    ):
        raise ValueError("Blocked machine link")
    if not _valid_timeout(timeout):
        raise ValueError("Link timeout must be positive and finite")
    _reject_documentation_link(link)
    return socket.create_connection(
        (_ipv4(link.target_ip), _port(link.port)), timeout, source_address=(_ipv4(link.source_ip), 0)
    )


def check_health(pair: Pair, *, timeout: float = 2.0) -> dict[str, str]:
    """Perform fresh TCP probes and report every expected link kind."""
    if not _valid_timeout(timeout):
        raise ValueError("Link timeout must be positive and finite")
    health = dict.fromkeys(LINK_KINDS, "missing")
    health.update(dict.fromkeys(sorted(pair.blocked), "blocked"))

    def probe(link: Link) -> str:
        try:
            if _is_documentation_link(link):
                return "down"
            with open_stream(link, timeout=timeout):
                return "up"
        except (OSError, ValueError):
            return "down"

    with ThreadPoolExecutor(max_workers=len(LINK_KINDS)) as pool:
        health.update(zip((link.kind for link in pair.links), pool.map(probe, pair.links)))
    return health


@dataclass(frozen=True)
class Stream:
    link: Link
    weight: Fraction


def pick_streams(pair: Pair, health: Mapping[str, str], *, bulk: bool = True) -> tuple[Stream, ...]:
    """Normalize measured Mbps across eligible links using fresh health results."""

    def eligible(link: Link) -> bool:
        try:
            return not _is_documentation_link(link) and not _blocked(link.kind, link.source_ip, link.target_ip)
        except ValueError:
            return False

    links = [link for link in pair.links if health.get(link.kind) == "up" and eligible(link)]
    if bulk and pair.target.bulk_preference:
        preferred = [link for link in links if link.kind == pair.target.bulk_preference]
        links = preferred or links
    rates = [Fraction(str(link.measured_mbps)) for link in links]
    total = sum(rates)
    return tuple(Stream(link, rate / total) for link, rate in zip(links, rates))


@dataclass(frozen=True)
class ByteRange:
    offset: int
    size: int


@dataclass(frozen=True)
class TransferReport:
    health: dict[str, str]
    bytes_sent: int
    pending: tuple[ByteRange, ...]

    @property
    def complete(self) -> bool:
        return not self.pending


def _split(byte_range: ByteRange, streams: tuple[Stream, ...]):
    # Largest remainder keeps the total exact, including for small or uneven payloads.
    shares = [byte_range.size * stream.weight for stream in streams]
    sizes = [int(share) for share in shares]
    order = sorted(range(len(streams)), key=lambda index: shares[index] - sizes[index], reverse=True)
    for index in order[: byte_range.size - sum(sizes)]:
        sizes[index] += 1

    offset = byte_range.offset
    for stream, size in zip(streams, sizes):
        if size:
            yield stream.link, ByteRange(offset, size)
            offset += size


def _bounded_send(  # noqa: C901 - one lock protects the timeout/callback completion state machine.
    send_range, link: Link, item: ByteRange, data: memoryview, timeout: float
) -> tuple[bool, bool]:
    if not CALLBACK_WORKERS.acquire(blocking=False):
        return False, True
    deadline = time.monotonic() + timeout
    state_lock = threading.Lock()
    complete = threading.Event()
    state = {"timed_out": False, "finished_at": None, "outcome": None, "hook_reported": False}

    def finish(outcome) -> None:
        with state_lock:
            if state["timed_out"]:
                late = isinstance(outcome, BaseException) and not isinstance(outcome, Exception)
                if late:
                    state["hook_reported"] = True
            else:
                late = False
                state["finished_at"] = time.monotonic()
                state["outcome"] = outcome
                complete.set()
        if late and isinstance(outcome, BaseException) and not isinstance(outcome, Exception):
            args = threading.ExceptHookArgs((type(outcome), outcome, outcome.__traceback__, threading.current_thread()))
            threading.excepthook(args)

    def invoke():
        try:
            send_range(link, item.offset, data[item.offset : item.offset + item.size])
        except BaseException as error:  # noqa: BLE001 - preserve process-control exceptions across the worker boundary.
            finish(error)
        else:
            finish(None)

    def bounded_invoke():
        try:
            invoke()
        finally:
            CALLBACK_WORKERS.release()

    try:
        worker = threading.Thread(target=bounded_invoke, name="agiw-link-send", daemon=True)
        worker.start()
    except BaseException:
        CALLBACK_WORKERS.release()
        raise
    complete.wait(timeout=max(0, deadline - time.monotonic()))
    timed_out = False
    late_control_error = None
    with state_lock:
        finished_at = state["finished_at"]
        if finished_at is None or finished_at > deadline:
            state["timed_out"] = True
            timed_out = True
            outcome = state["outcome"]
            if isinstance(outcome, BaseException) and not isinstance(outcome, Exception) and not state["hook_reported"]:
                late_control_error = outcome
                state["hook_reported"] = True
        else:
            outcome = state["outcome"]
    if late_control_error is not None:
        args = threading.ExceptHookArgs(
            (type(late_control_error), late_control_error, late_control_error.__traceback__, worker)
        )
        threading.excepthook(args)
    if timed_out:
        return False, False
    if isinstance(outcome, BaseException) and not isinstance(outcome, Exception):
        raise outcome
    return outcome is None, False


def _collect_transfer_results(attempts):
    pending = []
    failed_links = []
    capacity_hit = False
    callback_error = None
    for link, attempt in attempts.items():
        try:
            remaining, busy = attempt.result()
        except BaseException as error:  # noqa: BLE001 - drain sibling callbacks before propagating.
            if callback_error is None:
                callback_error = error
            continue
        if remaining:
            pending.extend(remaining)
            if busy:
                capacity_hit = True
            else:
                failed_links.append(link)
    if callback_error is not None:
        raise callback_error
    return pending, failed_links, capacity_hit


def transfer(
    pair: Pair,
    payload: bytes,
    send_range: Callable[[Link, int, memoryview], None],
    *,
    bulk: bool = True,
    probe_timeout: float = 2.0,
    send_timeout: float = 30.0,
) -> TransferReport:
    """Send concurrent byte ranges and redistribute only unacknowledged ranges.

    The transport must acknowledge each completed range before returning and
    make repeated writes to the same offset idempotent. Timed-out callbacks may
    finish later, so retries can overlap an earlier attempt.
    """
    if not _valid_timeout(send_timeout):
        raise ValueError("Send timeout must be positive and finite")
    if type(payload) is not bytes:
        raise TypeError("Transfer payload must be immutable bytes")
    health = check_health(pair, timeout=probe_timeout)
    data = memoryview(payload)
    pending = [ByteRange(0, len(data))] if data else []

    def send_ranges(link: Link, ranges: list[ByteRange]) -> tuple[list[ByteRange], bool]:
        for index, item in enumerate(ranges):
            success, capacity_hit = _bounded_send(send_range, link, item, data, send_timeout)
            if not success:
                return ranges[index:], capacity_hit
        return [], False

    with ThreadPoolExecutor(max_workers=len(LINK_KINDS)) as pool:
        while pending:
            streams = pick_streams(pair, health, bulk=bulk)
            if not streams:
                break
            batches: dict[Link, list[ByteRange]] = {}
            for item in pending:
                for link, part in _split(item, streams):
                    batches.setdefault(link, []).append(part)
            attempts = {link: pool.submit(send_ranges, link, ranges) for link, ranges in batches.items()}
            pending, failed_links, capacity_hit = _collect_transfer_results(attempts)
            for link in failed_links:
                health[link.kind] = "down"
            pending.sort(key=lambda item: item.offset)
            if capacity_hit:
                break
    return TransferReport(health, len(data) - sum(item.size for item in pending), tuple(pending))
