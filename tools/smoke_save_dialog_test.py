"""Offline checks for Save As dialog confirmation and timeout diagnostics in smoke-browser.py."""

import contextlib
import importlib.util
import io
from pathlib import Path
import unittest


def _load_smoke():
    path = Path(__file__).with_name("smoke-browser.py")
    spec = importlib.util.spec_from_file_location("smoke_browser_under_test", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


smoke = _load_smoke()


class FakeWin:
    def __init__(self, nodes, foreground=None, post_results=None):
        self.nodes = nodes
        self.foreground = foreground
        self.post_results = list(post_results or [])
        self.posted = []

    def iter_windows(self):
        return [hwnd for hwnd, data in self.nodes.items() if data.get("top_level")]

    def iter_children(self, hwnd):
        result = []
        stack = list(self.nodes[hwnd].get("children", []))
        while stack:
            child = stack.pop(0)
            result.append(child)
            stack = list(self.nodes[child].get("children", [])) + stack
        return result

    def owner_pid(self, hwnd):
        return self.nodes[hwnd]["pid"]

    def is_visible(self, hwnd):
        return self.nodes[hwnd].get("visible", True)

    def is_enabled(self, hwnd):
        return self.nodes[hwnd].get("enabled", True)

    def class_name(self, hwnd):
        return self.nodes[hwnd].get("class", "")

    def window_text(self, hwnd):
        return self.nodes[hwnd].get("title", "")

    def dlg_item(self, hwnd, ctrl_id):
        for child in self.nodes[hwnd].get("children", []):
            if self.nodes[child].get("id") == ctrl_id:
                return child
        return None

    def dlg_ctrl_id(self, hwnd):
        return self.nodes[hwnd].get("id", 0)

    def parent(self, hwnd):
        return self.nodes[hwnd].get("parent")

    def foreground_hwnd(self):
        return self.foreground

    def post_message(self, hwnd, msg, wparam, lparam):
        self.posted.append((hwnd, msg, wparam, lparam))
        if self.post_results:
            return self.post_results.pop(0)
        return (True, 0)


class SaveDialogTests(unittest.TestCase):
    def _dialog_tree(self, pid=42, dlg_enabled=True, btn_enabled=True, btn_visible=True, nested=False, title="Save As"):
        if nested:
            return {
                0x100: {"top_level": True, "pid": pid, "class": "#32770", "title": title, "enabled": dlg_enabled, "children": [0x200]},
                0x200: {"pid": pid, "class": "DirectUIHWND", "title": "", "parent": 0x100, "children": [0x301]},
                0x301: {"pid": pid, "class": "Button", "title": "&Save", "id": 1, "enabled": btn_enabled, "visible": btn_visible, "parent": 0x200},
            }
        return {
            0x100: {"top_level": True, "pid": pid, "class": "#32770", "title": title, "enabled": dlg_enabled, "children": [0x301, 0x302]},
            0x301: {"pid": pid, "class": "Button", "title": "&Save", "id": 1, "enabled": btn_enabled, "visible": btn_visible, "parent": 0x100},
            0x302: {"pid": pid, "class": "Button", "title": "Cancel", "id": 2, "enabled": True, "visible": True, "parent": 0x100},
        }

    def test_scopes_strictly_to_pid_and_uses_wm_command_when_unfocused(self):
        nodes = {
            0x900: {"top_level": True, "pid": 999, "class": "#32770", "title": "Save As", "children": [0x901]},
            0x901: {"pid": 999, "class": "Button", "title": "&Save", "id": 1, "parent": 0x900},
        }
        nodes.update(self._dialog_tree(pid=42))
        win = FakeWin(nodes, foreground=0x900)
        attempts = {}

        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertTrue(smoke.confirm_save(42, attempts=attempts, win=win, now=1.0))
        self.assertEqual(win.posted, [(0x100, smoke.SAVE_WM_COMMAND, smoke.SAVE_IDOK, 0x301)])
        self.assertIn("WM_COMMAND", out.getvalue())

    def test_retries_alternate_bm_click_and_wm_command_after_interval(self):
        win = FakeWin(self._dialog_tree(pid=42))
        attempts = {}

        with contextlib.redirect_stdout(io.StringIO()):
            # Use exact binary floats to test the interval boundary cleanly.
            self.assertTrue(smoke.confirm_save(42, attempts=attempts, retry_interval=0.5, win=win, now=10.0))
            self.assertFalse(smoke.confirm_save(42, attempts=attempts, retry_interval=0.5, win=win, now=10.25))
            self.assertTrue(smoke.confirm_save(42, attempts=attempts, retry_interval=0.5, win=win, now=10.5))
            self.assertTrue(smoke.confirm_save(42, attempts=attempts, retry_interval=0.5, win=win, now=11.0))

        self.assertEqual(
            win.posted,
            [
                (0x100, smoke.SAVE_WM_COMMAND, smoke.SAVE_IDOK, 0x301),
                (0x301, smoke.SAVE_BM_CLICK, 0, 0),
                (0x100, smoke.SAVE_WM_COMMAND, smoke.SAVE_IDOK, 0x301),
            ],
        )

    def test_falls_back_immediately_when_post_message_fails(self):
        win = FakeWin(self._dialog_tree(pid=42), post_results=[(False, 5), (True, 0)])
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertTrue(smoke.confirm_save(42, attempts={}, win=win, now=1.0))
        self.assertEqual(
            win.posted,
            [
                (0x100, smoke.SAVE_WM_COMMAND, smoke.SAVE_IDOK, 0x301),
                (0x301, smoke.SAVE_BM_CLICK, 0, 0),
            ],
        )
        self.assertIn("error 5", out.getvalue())

    def test_waits_for_enabled_visible_button_and_enabled_dialog(self):
        nodes = self._dialog_tree(pid=42, btn_enabled=False)
        win = FakeWin(nodes)
        attempts = {}

        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertFalse(smoke.confirm_save(42, attempts=attempts, win=win, now=1.0))
        self.assertEqual(win.posted, [])
        self.assertIn("not ready", out.getvalue())

        nodes[0x301]["enabled"] = True
        nodes[0x100]["enabled"] = False
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertFalse(smoke.confirm_save(42, attempts=attempts, win=win, now=1.5))
        self.assertEqual(win.posted, [])

        nodes[0x100]["enabled"] = True
        nodes[0x301]["visible"] = False
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertFalse(smoke.confirm_save(42, attempts=attempts, win=win, now=2.0))
        self.assertEqual(win.posted, [])

        nodes[0x301]["visible"] = True
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertTrue(smoke.confirm_save(42, attempts=attempts, win=win, now=2.5))
        self.assertEqual(win.posted, [(0x100, smoke.SAVE_WM_COMMAND, smoke.SAVE_IDOK, 0x301)])

    def test_finds_nested_idok_button(self):
        win = FakeWin(self._dialog_tree(pid=42, nested=True))
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertTrue(smoke.confirm_save(42, attempts={}, win=win, now=1.0))
        self.assertEqual(win.posted, [(0x200, smoke.SAVE_WM_COMMAND, smoke.SAVE_IDOK, 0x301)])

    def test_ignores_overwrite_prompt_without_idok(self):
        nodes = {
            0x100: {"top_level": True, "pid": 42, "class": "#32770", "title": "Confirm Save As", "children": [0x306]},
            0x306: {"pid": 42, "class": "Button", "title": "&Yes", "id": 6, "parent": 0x100},
        }
        win = FakeWin(nodes)
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertFalse(smoke.confirm_save(42, attempts={}, win=win, now=1.0))
        self.assertEqual(win.posted, [])

    def test_diagnostics_report_only_target_pid_and_hide_foreign_foreground(self):
        nodes = {
            0x900: {"top_level": True, "pid": 999, "class": "#32770", "title": "Secret Other App", "children": [0x901]},
            0x901: {"pid": 999, "class": "Button", "title": "OK", "id": 1, "parent": 0x900},
            0x400: {"top_level": True, "pid": 42, "class": "TachyonWindow", "title": "Tachyon", "visible": True},
        }
        nodes.update(self._dialog_tree(pid=42, btn_enabled=False))
        win = FakeWin(nodes, foreground=0x900)
        info = smoke.describe_save_dialogs(42, win=win)

        self.assertEqual(info["pid"], 42)
        self.assertFalse(info["foreground_is_pid"])
        self.assertIsNone(info["foreground_hwnd"])
        self.assertEqual([w["hwnd"] for w in info["windows"]], ["0x400", "0x100"])
        self.assertNotIn("Secret Other App", repr(info))
        dialog = info["windows"][1]
        self.assertEqual(len(dialog["buttons"]), 2)
        self.assertEqual(dialog["buttons"][0]["id"], 1)
        self.assertFalse(dialog["buttons"][0]["enabled"])

    def test_wait_for_save_waits_longer_while_owner_disabled(self):
        class FakeProc:
            def poll(self):
                return None

        nodes = {0x400: {"top_level": True, "pid": 42, "class": "TachyonWindow", "title": "Tachyon", "visible": True, "enabled": False}}
        win = FakeWin(nodes)
        t = [0.0]
        attempts = {}

        def fake_sleep(dt):
            t[0] += dt

        checks = [0]

        def check():
            checks[0] += 1
            if t[0] >= 20.0:
                return "saved.txt"
            return None

        from unittest import mock

        with mock.patch.object(smoke, "main_window", return_value=0x400), contextlib.redirect_stdout(io.StringIO()) as out:
            result = smoke.wait_for_save(
                FakeProc(),
                "personal file saved",
                check,
                42,
                attempts,
                timeout=15,
                modal_timeout=30,
                win=win,
                sleep=fake_sleep,
                clock=lambda: t[0],
            )
        self.assertEqual(result, "saved.txt")
        self.assertIn("owner window", out.getvalue().lower())

    def test_wait_for_save_times_out_after_dialog_appears(self):
        class FakeProc:
            def poll(self):
                return None

        win = FakeWin(self._dialog_tree(pid=42))
        t = [0.0]
        from unittest import mock

        with mock.patch.object(smoke, "main_window", return_value=0x400):
            with self.assertRaises(RuntimeError):
                smoke.wait_for_save(
                    FakeProc(),
                    "personal file saved",
                    lambda: None,
                    42,
                    {0x100: {"count": 1}},
                    timeout=15,
                    modal_timeout=90,
                    win=win,
                    sleep=lambda dt: t.__setitem__(0, t[0] + dt),
                    clock=lambda: t[0],
                )
        self.assertLess(t[0], 20.0)


if __name__ == "__main__":
    unittest.main()
