"""Source-bound transfer planning for explicit fleet links."""

import ipaddress
import json
import os
import re
import socket
import sys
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
            if str(address) == value and not (address.is_unspecified or address.is_multicast or address.is_reserved):
                return value
    except ValueError:
        pass
    raise ValueError("Expected a literal unicast IPv4 link address")


def _port(value: object) -> int:
    if type(value) is not int or not 1 <= value <= 65535 or value in RESERVED_PORTS:
        raise ValueError("Invalid or reserved link service port")
    return value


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
    if not isfinite(timeout) or timeout <= 0:
        raise ValueError("Link timeout must be positive and finite")
    return socket.create_connection(
        (_ipv4(link.target_ip), _port(link.port)), timeout, source_address=(_ipv4(link.source_ip), 0)
    )


def check_health(pair: Pair, *, timeout: float = 2.0) -> dict[str, str]:
    """Perform fresh TCP probes and report every expected link kind."""
    health = dict.fromkeys(LINK_KINDS, "missing")
    health.update(dict.fromkeys(sorted(pair.blocked), "blocked"))

    def probe(link: Link) -> str:
        try:
            with open_stream(link, timeout=timeout):
                return "up"
        except OSError:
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
    links = [
        link
        for link in pair.links
        if health.get(link.kind) == "up" and not _blocked(link.kind, link.source_ip, link.target_ip)
    ]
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


def transfer(
    pair: Pair,
    payload: bytes,
    send_range: Callable[[Link, int, memoryview], None],
    *,
    bulk: bool = True,
    probe_timeout: float = 2.0,
) -> TransferReport:
    """Send concurrent byte ranges and redistribute only unacknowledged ranges.

    The transport must acknowledge each completed range before returning, raise
    OSError for stream failures, and tolerate retried offsets after partial writes
    or lost acknowledgments. It must enforce its own I/O deadlines.
    """
    health = check_health(pair, timeout=probe_timeout)
    data = memoryview(payload)
    pending = [ByteRange(0, len(data))] if data else []

    def send_ranges(link: Link, ranges: list[ByteRange]) -> list[ByteRange]:
        for index, item in enumerate(ranges):
            try:
                send_range(link, item.offset, data[item.offset : item.offset + item.size])
            except OSError:
                return ranges[index:]
        return []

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
            pending = []
            for link, attempt in attempts.items():
                remaining = attempt.result()
                if remaining:
                    health[link.kind] = "down"
                    pending.extend(remaining)
            pending.sort(key=lambda item: item.offset)
    return TransferReport(health, len(data) - sum(item.size for item in pending), tuple(pending))
