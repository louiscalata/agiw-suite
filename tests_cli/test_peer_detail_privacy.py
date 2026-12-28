import hashlib
import hmac
import json
import time
import unittest
from types import SimpleNamespace
from unittest import mock

from support import pl

SECRET = "/Users/fakeuser/secret"
ACCOUNT = "Users/fakeuser"


def status_file(components):
    """What file_status returns: the monitor JSON, unsanitized (peer_link.py:1094)."""
    return {
        "schemaVersion": 1,
        "kind": "agiw-peer",
        "host": "windows",
        "platform": "windows",
        "observedAt": "2026-01-01T00:00:00.000Z",
        "models": [{"id": "m", "host": "windows", "loadedState": "inactive"}],
        "components": components,
    }


class ComponentDetailStaysLocal(unittest.TestCase):
    """Free-text component detail stays on the machine; only a component's own fixed sentence crosses."""

    def test_only_the_fixed_sentence_for_the_components_state_crosses(self):
        label, details = dict((cid, (lab, det)) for cid, lab, det in pl.COMPONENTS)["nisi"]
        ready, partial = details["ready"], details["partial"]
        cases = (
            (ready, "ready", True),  # exactly the fixed sentence for its state
            (ready + " " + SECRET, "ready", False),  # the fixed sentence with extra text appended
            (partial, "ready", False),  # another state's fixed sentence
            (ready, "no-such-state", False),  # a state this table does not know
            (SECRET, "ready", False),
            (None, "ready", False),
            (5, "ready", False),
        )
        for detail, state, crosses in cases:
            with self.subTest(detail=str(detail)[:40], state=state):
                out = pl.project_status(
                    pl.validate_status(
                        status_file([{"id": "nisi", "label": "x", "state": state, "detail": detail}]), "windows"
                    )
                )
                row = out["components"][0]
                self.assertEqual(row.get("detail"), detail if crosses else None)
                self.assertEqual(row["label"], label)  # the label is the table's, never the peer's
                self.assertNotIn(SECRET, json.dumps(out))

    def test_status_file_and_windows_detail_do_not_cross_the_link(self):
        # Windows pc_status keeps this detail (lanes.py:492-495); file_status serves it.
        doc = status_file(
            [
                {"id": "nisi", "label": "Nisi route adapter", "state": "ready", "detail": SECRET},
                {"id": "jev", "label": "Jev", "state": "configured", "detail": ACCOUNT, "lastJudgedAgeSeconds": 12},
                {"id": "pair", "detail": SECRET},
            ]
        )
        out = pl.project_status(pl.validate_status(doc, "windows"))
        blob = json.dumps(out)
        self.assertNotIn(SECRET, blob)
        self.assertNotIn(ACCOUNT, blob)
        self.assertEqual([row["id"] for row in out["components"]], ["nisi", "jev"])
        self.assertTrue(all("detail" not in row for row in out["components"]))
        self.assertEqual(out["components"][1]["lastJudgedAgeSeconds"], 12)

    def test_signed_lan_answer_omits_detail_and_keeps_a_valid_signature(self):
        doc = status_file(
            [
                {"id": "nisi", "label": "Nisi", "state": "ready", "detail": SECRET},
                {"id": "jev", "label": "Jev", "state": "configured", "detail": ACCOUNT},
            ]
        )
        now = time.time()
        doc["observedAt"] = pl._iso(now)
        doc["models"][0]["id"] = SECRET + "/sample.gguf"
        node, requester, key, nonce, ts = "server-node", "peer-node", b"k" * 32, "d" * 32, str(now)
        keys = pl.Subkeys(key)
        path = pl.PREFIX + "/status"
        request = "\n".join(("GET", path, requester, node, ts, nonce, "192.0.2.1:8768")).encode()
        link = pl.PeerLink.__new__(pl.PeerLink)
        link.node, link.host, link._lock = node, "windows", pl.threading.RLock()
        link.status_provider = lambda: doc
        link.trusted = lambda: {requester: {"key": key}}
        link.nonces_for = lambda peer: pl.NonceCache()
        handler = pl.LinkHandler.__new__(pl.LinkHandler)
        handler.server = SimpleNamespace(link=link)
        handler.connection = SimpleNamespace(getsockname=lambda: ("192.0.2.1", 8768))
        handler.headers = {
            "X-Agiw-Node": requester,
            "X-Agiw-Ts": ts,
            "X-Agiw-Nonce": nonce,
            "X-Agiw-Sig": hmac.new(keys.request, request, hashlib.sha256).hexdigest(),
        }
        handler._send = mock.Mock()
        handler._status()  # real request authentication, projection and reply signing; no socket
        code, body, headers = handler._send.call_args[0]
        self.assertEqual(code, 200)
        self.assertEqual(json.loads(body)["models"][0]["id"], "sample")
        self.assertNotIn(SECRET.encode(), body)
        self.assertNotIn(ACCOUNT.encode(), body)
        self.assertTrue(all("detail" not in row for row in json.loads(body)["components"]))
        expected = hmac.new(keys.reply, pl._reply_header(nonce, node, requester) + body, hashlib.sha256).hexdigest()
        self.assertEqual(headers, {"X-Agiw-Node": node, "X-Agiw-Sig": expected})

    def test_lmstudio_and_minimal_documents_have_no_component_detail(self):
        for doc in (
            {
                "schemaVersion": 1,
                "kind": "agiw-peer",
                "host": "mac",
                "platform": "mac",
                "observedAt": "2026-01-01T00:00:00.000Z",
                "health": "ok",
                "producer": "agiw-peer-link lmstudio",
                "models": [],
            },
            {
                "schemaVersion": 1,
                "kind": "agiw-peer",
                "host": "linux",
                "platform": "linux",
                "observedAt": "2026-01-01T00:00:00.000Z",
                "health": "unknown",
                "producer": "agiw-peer-link minimal",
                "models": [],
            },
        ):
            out = pl.project_status(pl.validate_status(doc, doc["platform"]))
            self.assertNotIn("components", out)
