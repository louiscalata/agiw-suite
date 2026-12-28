"""Model inventory detection for llama-server and LM Studio."""

import unittest

from agiw.fleet_local_pilot import Refused, detect_models, readiness
from agiw.windows_worker import Worker

BASE = "http://127.0.0.1:19999"


class ModelDetectionTests(unittest.TestCase):
    def test_llama_server_first(self):
        seen = []

        def getter(url):
            seen.append(url)
            if url.endswith("/health"):
                return {"status": "ok"}
            return {"data": [{"id": "a"}, {"id": "b"}]}

        self.assertEqual(detect_models(BASE, getter), (["a", "b"], "llama-server"))
        self.assertEqual(seen, [BASE + "/health", BASE + "/v1/models"])

    def test_404_falls_back_to_lm_studio_loaded_only(self):
        def getter(url):
            if url.endswith("/health"):
                return {"status": "ok"}
            if url.endswith("/v1/models"):
                raise Refused("HEALTH_HTTP")  # 404
            return {
                "data": [
                    {"id": "loaded-one", "state": "loaded", "loaded_context_length": 4096},
                    {"id": "not-loaded", "state": "not_loaded"},
                    {"id": "no-state"},
                ]
            }

        self.assertEqual(
            detect_models(BASE, getter),
            (["loaded-one"], "lm-studio"),
        )

    def test_ready_requires_resident_lm_studio_model(self):
        url = BASE + "/v1/chat/completions"

        def getter(path):
            if path.endswith("/health"):
                return {"error": "Unexpected endpoint"}
            if path.endswith("/v1/models"):
                return {"data": [{"id": "a"}]}
            return {"data": [dict(fields, id="a")]}

        worker = Worker("m5-macbook-pro", "a", url, ".", probe=lambda: detect_models(BASE, getter), commit=lambda: None)
        for fields, ready in (
            ({"state": "not-loaded"}, False),
            ({"state": "loaded"}, False),
            ({"state": "loaded", "loaded_context_length": True}, False),
            ({"state": "loaded", "loaded_context_length": 8192}, True),
        ):
            with self.subTest(fields=fields):
                self.assertIs(worker.ready()["model_ready"], ready)
                if ready:
                    self.assertTrue(readiness(url, "a", getter).local_model_ready)
                else:
                    with self.assertRaisesRegex(Refused, "MODEL_NOT_VERIFIED"):
                        readiness(url, "a", getter)

    def test_both_fail_is_refused(self):
        def getter(url):
            raise Refused("HEALTH_HTTP")

        with self.assertRaises(Refused):
            detect_models(BASE, getter)

    def test_malformed_200_is_not_fallback(self):
        def getter(url):
            return {"status": "ok"} if url.endswith("/health") else {"unexpected": True}

        with self.assertRaises(Refused):
            detect_models(BASE, getter)

    def test_cap(self):
        def getter(url):
            if url.endswith("/health"):
                return {"status": "ok"}
            return {"data": [{"id": str(i)} for i in range(65)]}

        with self.assertRaises(Refused):
            detect_models(BASE, getter)


if __name__ == "__main__":
    unittest.main()
