import importlib.util
from pathlib import Path
import unittest
from unittest.mock import patch


spec = importlib.util.spec_from_file_location("smoke_cpu", Path(__file__).with_name("smoke-browser.py"))
smoke = importlib.util.module_from_spec(spec)
spec.loader.exec_module(smoke)


class CpuOpen(unittest.TestCase):
    def test_status_only_after_lost_reply(self):
        calls = []

        def request(owner, method, **args):
            calls.append((owner, method, args))
            if method == "open":
                raise TimeoutError()
            return {"tabs": [{"tab": 83, "loading": True, "url": "private", "title": "private"}]}

        with self.assertRaises(RuntimeError) as caught:
            smoke.cpu_open(request, "other", "media", snapshot=False)
        self.assertEqual(calls, [("other", "open", {"snapshot": False}), ("other", "tabs", {"mine": True})])
        self.assertIsInstance(caught.exception.__cause__, TimeoutError)
        self.assertIn("83", str(caught.exception))
        self.assertIn("media", str(caught.exception))
        self.assertNotIn("private", str(caught.exception))

    def test_timeout_preserves_cause_and_never_repeats_open(self):
        with patch.object(smoke, "urlopen", side_effect=TimeoutError()) as send:
            def request(_, method, **args):
                return smoke.http_call("http://localhost/private", method, args, {})

            with self.assertRaises(RuntimeError) as caught:
                smoke.cpu_open(request, "cpu", "idle")
            self.assertEqual(send.call_count, 2)
            self.assertIn("TimeoutError", str(caught.exception.__cause__))
            self.assertNotIn("private", str(caught.exception.__cause__))

    def test_success_uses_no_probe(self):
        calls = []

        def request(owner, method, **args):
            calls.append(method)
            return {"tab": 83}

        self.assertEqual(smoke.cpu_open(request, "cpu", "busy"), 83)
        self.assertEqual(calls, ["open"])
