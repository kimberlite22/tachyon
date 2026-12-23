"""Exercise agent tab isolation, devtools_scope guardrail, and unblocked browsing on loopback."""
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from threading import Thread
from urllib.request import Request, urlopen


@contextmanager
def synthetic_proxy():
    # .zz is an unassigned test country code. Never forward a request.
    class Proxy(BaseHTTPRequestHandler):
        def do_GET(self):
            if not self.path.startswith("http://www.google.zz/search"):
                return self.send_error(404)
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            self.end_headers()
            self.wfile.write(b"<title>Regional search fixture</title><p>Local results</p>")

        def log_message(self, *args):
            pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Proxy) as server:
        Thread(target=server.serve_forever, daemon=True).start()
        try:
            yield f"http://127.0.0.1:{server.server_port}"
        finally:
            server.shutdown()


def close_as_tim(call, session, tab, root, wait_for):
    """Agent closes leave a tab Tim used. Close it the way his own tab close does."""
    try:
        call("close_tab", session=session, tab_id=tab)
        raise AssertionError("An agent closed a tab Tim used")
    except RuntimeError as err:
        assert "Tim used this tab" in str(err), err
    row = next(t for t in json.loads(call("tabs", session=session, mine=True)["text"])["tabs"]
               if t["tab"] == tab)
    # The page target closes as with window.close, outside any agent command.
    port = (root / "cdp-port.txt").read_text().strip()
    with urlopen(f"http://127.0.0.1:{port}/json/close/{row['cdp_target']}", timeout=5) as response:
        assert response.status == 200
    wait_for("Tim's tab close", lambda: all(
        t["tab_id"] != tab for t in json.loads(call("list_tabs", session=session)["text"])["tabs"]), 5)


def check_pacing(endpoint, call, credentials, wait_for, personal, restore, log):
    class Pages(BaseHTTPRequestHandler):
        def do_GET(self):
            path = self.path.partition("?")[0]
            self.send_response({"/limit": 429, "/denied": 403}.get(path, 200))
            self.send_header("Content-Type", "text/html")
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write({
                "/denied": b"<title>Access denied</title><h1 id=login>Forbidden body</h1>",
                "/limit": b"<title>Rate limited</title><p>Too many requests</p>",
                "/consent": b"<title>Consent</title><dialog open>Accept all cookies</dialog><p>Main content</p>",
            }.get(path, b"<title>Local fixture</title><p>Ordinary page</p>"))

        def log_message(self, *args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Pages)
    Thread(target=server.serve_forever, daemon=True).start()
    origin = f"http://127.0.0.1:{server.server_port}"

    def request(session, tool, **arguments):
        payload = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
            "name": tool, "arguments": arguments, "_meta": credentials(session)}}).encode()
        req = Request(endpoint, data=payload, headers={"Content-Type": "application/json"})
        with urlopen(req, timeout=20) as response:
            result = json.loads(response.read().decode())["result"]
        text = result["content"][0]["text"]
        # A refused call answers in plain words, not JSON.
        return result, text if result.get("isError") else json.loads(text)

    try:
        # Consent dialogs, 403, and 429 return real page content instead of being intercepted.
        for path, expected in [("/consent", "Consent"), ("/denied", "Access denied"), ("/limit", "Rate limited")]:
            res, info = request("a", "open", url=origin + path)
            assert not res.get("isError"), (path, res)
            assert info["title"] == expected, (path, info)
            call("close_tab", session="a", tab_id=info["tab"])

        # Foreign session cannot inspect or drive another session's tab.
        res, own = request("a", "open", url=origin + "/ok")
        assert not res.get("isError"), res
        foreign_res, _ = request("b", "read", tab=own["tab"])
        assert foreign_res.get("isError"), foreign_res

        # Automated scrolling on Google Search works without scroll_refused.
        res, search = request("a", "open", url="http://www.google.zz/search?q=test")
        assert not res.get("isError") and search["title"] == "Regional search fixture", (res, search)
        scroll_res, scroll_info = request("a", "scroll", tab=search["tab"], y=200)
        assert not scroll_res.get("isError") and scroll_info.get("status") != "scroll_refused", (scroll_res, scroll_info)

        # guardrails lists only devtools_scope and toggles it per session with a logged reason.
        res, listed = request("a", "guardrails")
        assert not res.get("isError")
        assert [g["id"] for g in listed["guardrails"]] == ["devtools_scope"], listed

        refused_res, refused = request("a", "devtools", tab=own["tab"], method="Browser.getVersion")
        assert refused_res.get("isError") and "devtools_scope" in str(refused), (refused_res, refused)

        reason = "Smoke test of devtools_scope guardrail switch"
        res, listed = request("a", "guardrails", off=["devtools_scope"], reason=reason)
        assert not res.get("isError")
        assert any(g["id"] == "devtools_scope" and g["off"] for g in listed["guardrails"]), listed

        allowed_res, _ = request("a", "devtools", tab=own["tab"], method="Browser.getVersion")
        assert not allowed_res.get("isError"), allowed_res

        # Other session remains protected.
        res, own_b = request("b", "open", url=origin + "/ok")
        assert not res.get("isError"), res
        other_refused, _ = request("b", "devtools", tab=own_b["tab"], method="Browser.getVersion")
        assert other_refused.get("isError"), other_refused

        _, status_b = request("b", "browser_status")
        assert any(o["guardrail"] == "devtools_scope" and o["reason"] == reason
                   for o in status_b["guardrails_off"]), status_b
        wait_for("guardrail switch logged", lambda: f"switched the devtools_scope guardrail off: {reason}"
                 in log.read_text(encoding="utf-8", errors="replace"), 5)

        request("a", "guardrails", on=["devtools_scope"])
        refused_again, _ = request("a", "devtools", tab=own["tab"], method="Browser.getVersion")
        assert refused_again.get("isError"), refused_again

        call("activate_tab", tab_id=personal)
        print("Agent tab isolation, devtools_scope guardrail switch, and unblocked browsing passed", flush=True)
    finally:
        call("cleanup", session="a")
        call("cleanup", session="b")
        server.shutdown()
