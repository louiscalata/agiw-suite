"""Compare the vendored Nisi pin with the latest GitHub release.

The pin is ``MANIFEST_SHA256`` in ``bundle_nisi.py`` and the version inside the
manifest bytes that hash to it. The upstream repository is the ``owner/nisi``
named by that manifest's ``source_url``. The CLI only sends GET requests for
the public release manifest. It does not update the vendored copy.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass
from pathlib import Path

import bundle_nisi

_OWNER_TEXT = r"[A-Za-z0-9](?:[A-Za-z0-9-]{0,37}[A-Za-z0-9])?"
_VERSION_TEXT = r"(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)"
_SHA256 = re.compile(r"[a-f0-9]{64}\Z")
_VERSION = re.compile(rf"{_VERSION_TEXT}\Z")
_UPSTREAM = re.compile(rf"{_OWNER_TEXT}/nisi\Z")
_SOURCE_URL = re.compile(rf"https://github\.com/({_OWNER_TEXT})/nisi/releases/tag/v({_VERSION_TEXT})\Z")
# Same release hosts scripts/vendor-sync.py already allows.
_ASSET_HOSTS = frozenset(
    {
        "github.com",
        "objects.githubusercontent.com",
        "release-assets.githubusercontent.com",
    }
)
_MAX_MANIFEST_BYTES = 65_536
_RELATIONS = frozenset({"ahead", "behind", "mismatch"})


class NisiPinError(Exception):
    """The vendored Nisi pin does not match the release it was compared with."""

    def __init__(self, relation: str, message: str) -> None:
        if relation not in _RELATIONS:
            raise ValueError(f"Unknown Nisi pin relation: {relation}")
        self.relation = relation
        super().__init__(message)


@dataclass(frozen=True)
class NisiPin:
    """A Nisi release identified by its version and manifest SHA-256."""

    version: str
    manifest_sha256: str

    def __post_init__(self) -> None:
        if _VERSION.fullmatch(self.version) is None:
            raise ValueError(f"Invalid Nisi version: {self.version!r}")
        if _SHA256.fullmatch(self.manifest_sha256) is None:
            raise ValueError(f"Invalid manifest SHA-256: {self.manifest_sha256!r}")


def _version_key(version: str) -> tuple[int, int, int]:
    match = _VERSION.fullmatch(version)
    if match is None:
        raise ValueError(f"Invalid Nisi version: {version!r}")
    return int(match.group(1)), int(match.group(2)), int(match.group(3))


def _require_upstream(upstream: str) -> str:
    if _UPSTREAM.fullmatch(upstream) is None:
        raise ValueError(f"Unexpected Nisi upstream: {upstream!r}")
    return upstream


def _object_pairs(pairs: list[tuple[str, object]]) -> dict[str, object]:
    result: dict[str, object] = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("Duplicate JSON key in Nisi manifest")
        result[key] = value
    return result


def _manifest_document(data: bytes) -> dict[str, object]:
    try:
        document = json.loads(data, object_pairs_hook=_object_pairs)
    except json.JSONDecodeError as exc:
        raise ValueError("Nisi manifest is not JSON") from exc
    if not isinstance(document, dict):
        raise ValueError("Nisi manifest is not a JSON object")
    return document


def pin_from_manifest_bytes(data: bytes) -> NisiPin:
    """Build a pin from manifest bytes. The SHA-256 is of those exact bytes."""
    version = _manifest_document(data).get("version")
    if not isinstance(version, str):
        raise ValueError("Nisi manifest has no version")
    return NisiPin(version, hashlib.sha256(data).hexdigest())


def upstream_from_manifest(manifest_bytes: bytes) -> str:
    """Return ``owner/nisi`` from the manifest ``source_url``."""
    document = _manifest_document(manifest_bytes)
    source = document.get("source_url")
    version = document.get("version")
    if not isinstance(source, str) or not isinstance(version, str):
        raise ValueError("Nisi manifest source_url or version is missing")
    match = _SOURCE_URL.fullmatch(source)
    if match is None or match.group(2) != version:
        raise ValueError("Nisi manifest source_url does not match its version")
    return f"{match.group(1)}/nisi"


def vendored_pin(manifest_sha256: str, manifest_bytes: bytes) -> NisiPin:
    """Return the pin recorded by ``MANIFEST_SHA256`` in ``bundle_nisi.py``.

    The version is read only when ``manifest_bytes`` hash to that constant.
    """
    if _SHA256.fullmatch(manifest_sha256) is None:
        raise ValueError(f"Invalid MANIFEST_SHA256 pinned in bundle_nisi.py: {manifest_sha256!r}")
    actual = hashlib.sha256(manifest_bytes).hexdigest()
    if actual != manifest_sha256:
        raise ValueError(
            f"Vendored Nisi manifest SHA-256 {actual} does not match "
            f"MANIFEST_SHA256 {manifest_sha256} pinned in bundle_nisi.py"
        )
    return NisiPin(pin_from_manifest_bytes(manifest_bytes).version, manifest_sha256)


def compare_nisi_pin(pinned: NisiPin, latest: NisiPin, upstream: str) -> None:
    """Return when ``pinned`` is ``latest``. Raise ``NisiPinError`` otherwise.

    Relation ``behind`` means the pinned version is older. That message names
    both versions, both manifest SHA-256 values, and the upstream.
    """
    upstream = _require_upstream(upstream)
    if pinned == latest:
        return
    pinned_key = _version_key(pinned.version)
    latest_key = _version_key(latest.version)
    pinned_text = f"Vendored Nisi {pinned.version} (manifest SHA-256 {pinned.manifest_sha256})"
    latest_text = f"the latest {upstream} release {latest.version} (manifest SHA-256 {latest.manifest_sha256})"
    if pinned_key < latest_key:
        relation = "behind"
        message = (
            f"{pinned_text} is behind {latest_text}. Update the vendored copy and MANIFEST_SHA256 in bundle_nisi.py."
        )
    elif pinned_key == latest_key:
        relation = "mismatch"
        message = f"{pinned_text} does not match {latest_text}."
    else:
        relation = "ahead"
        message = f"{pinned_text} is ahead of {latest_text}."
    raise NisiPinError(relation, message)


class _ReleaseRedirects(urllib.request.HTTPRedirectHandler):
    """Follow HTTPS GET redirects only to known release asset hosts."""

    max_redirections = 3

    def __init__(self) -> None:
        super().__init__()
        self.urls: list[str] = []

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        if req.data is not None or req.get_method() != "GET" or code not in (301, 302, 303, 307, 308):
            raise ValueError("Nisi release check only follows GET redirects")
        parts = urllib.parse.urlsplit(newurl)
        host = parts.hostname
        if (
            parts.scheme != "https"
            or parts.username
            or parts.password
            or parts.port not in (None, 443)
            or parts.fragment
            or host not in _ASSET_HOSTS
        ):
            raise ValueError(f"Unexpected Nisi release redirect host: {host!r}")
        self.urls.append(newurl)
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def _release_tag(urls: list[str], owner: str) -> str:
    pattern = re.compile(
        rf"https://github\.com/{re.escape(owner)}/nisi/releases/download/"
        rf"(v{_VERSION_TEXT})/manifest\.json\Z"
    )
    found = []
    for url in urls:
        parts = urllib.parse.urlsplit(url)
        clean = urllib.parse.urlunsplit((parts.scheme, parts.netloc, parts.path, "", ""))
        match = pattern.fullmatch(clean)
        if match:
            found.append(match.group(1))
    if len(found) != 1:
        raise ValueError("Latest Nisi release URL did not identify one stable tag")
    return found[0]


def _fetch_latest_release_pin(upstream: str) -> NisiPin:
    """GET the latest release manifest. The request has no body."""
    owner = _require_upstream(upstream).split("/", 1)[0]
    redirects = _ReleaseRedirects()
    opener = urllib.request.build_opener(redirects)
    request = urllib.request.Request(
        f"https://github.com/{owner}/nisi/releases/latest/download/manifest.json",
        method="GET",
        headers={
            "Accept": "application/octet-stream, application/json",
            "Accept-Encoding": "identity",
            "User-Agent": "agiw-suite-nisi-pin-check",
        },
    )
    try:
        with opener.open(request, timeout=30) as response:
            status = response.status
            if status != 200:
                raise ValueError(f"Latest Nisi release manifest request returned HTTP {status}")
            body = response.read(_MAX_MANIFEST_BYTES + 1)
    except urllib.error.HTTPError as exc:
        exc.close()
        if exc.code == 404:
            raise ValueError(
                "The latest Nisi release has no manifest.json asset, so the vendored pin cannot be compared."
            ) from exc
        raise ValueError(f"Could not download the latest Nisi manifest (HTTP {exc.code})") from exc
    except urllib.error.URLError as exc:
        raise ValueError("Could not download the latest Nisi manifest") from exc
    if len(body) > _MAX_MANIFEST_BYTES:
        raise ValueError("Nisi release manifest is too large")
    tag = _release_tag(redirects.urls, owner)
    latest = pin_from_manifest_bytes(body)
    if tag != "v" + latest.version:
        raise ValueError(f"Latest Nisi release tag {tag} does not match manifest version {latest.version}")
    if upstream_from_manifest(body) != upstream:
        raise ValueError("Latest Nisi release manifest is not from the pinned upstream")
    return latest


def main(argv: list[str] | None = None) -> int:
    """Compare the vendored pin with the latest release and return a process status."""
    argparse.ArgumentParser(description=__doc__).parse_args(argv)
    try:
        manifest_bytes = (Path(__file__).resolve().parent / "vendor" / "nisi" / "manifest.json").read_bytes()
        pinned = vendored_pin(bundle_nisi.MANIFEST_SHA256, manifest_bytes)
        upstream = upstream_from_manifest(manifest_bytes)
        verified = bundle_nisi.verify()
        if verified.get("version") != pinned.version:
            raise ValueError("bundle_nisi.verify version does not match the pinned manifest")
        compare_nisi_pin(pinned, _fetch_latest_release_pin(upstream), upstream)
    except (NisiPinError, OSError, ValueError) as exc:
        sys.stderr.write(f"{exc}\n")
        return 1
    sys.stdout.write(
        f"Vendored Nisi {pinned.version} matches the latest {upstream} release "
        f"(manifest SHA-256 {pinned.manifest_sha256}).\n"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
