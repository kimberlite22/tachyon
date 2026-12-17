"""Exercise the browser's shared site budget against loopback only."""
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from threading import Event, Thread
import time
from urllib.request import Request, urlopen


def check_pacing(endpoint, call, wait_for, personal, restore):
    entered, release = Event(), Event()
    hits = []

    class Pages(BaseHTTPRequestHandler):
        def do_GET(self):
            path = self.path.partition("?")[0]
            hits.append(path)
            if path.startswith("/slow"):
                entered.set()
                release.wait(10)
            self.send_response(429 if path == "/limit" else 200)
            self.send_header("Content-Type", "text/html")
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write({
                "/slow-captcha": b"<title>Captcha</title><h1>Complete the puzzle</h1>private-token",
                "/consent": b"<title>Consent</title><dialog open>Accept all cookies</dialog>",
                "/traffic": b"<h1>Unusual traffic from your computer network</h1>",
            }.get(path, b"<title>Local fixture</title><p>Ordinary article about CAPTCHA systems</p>"))

        def log_message(self, *args):
            pass

    def request(session, name, **args):
        data = json.dumps({"jsonrpc": "2.0", "id": 8, "method": "tools/call",
                           "params": {"name": name, "_meta": {"tachyon/session": session},
                                      "arguments": args}}).encode()
        with urlopen(Request(endpoint, data=data), timeout=15) as response:
            result = json.load(response)["result"]
        info = json.loads(result["content"][0]["text"])
        if result.get("isError"):
            assert result["structuredContent"] == info and "private-token" not in str(result), result
        return info

    with ThreadingHTTPServer(("127.0.0.1", 0), Pages) as server, ThreadPoolExecutor() as pool:
        Thread(target=server.serve_forever, daemon=True).start()
        origin = f"http://127.0.0.1:{server.server_port}"
        try:
            tab = request("a", "open", url=origin + "/slow", wait=False)["tab"]
            assert entered.wait(5)
            # Even after the minimum interval expires, the second session cannot load.
            queued = pool.submit(request, "b", "open", url=origin + "/forbidden")
            paced = queued.result(timeout=5)
            assert paced["status"] == "paced" and paced["waited_ms"] >= 1700, paced
            assert "/forbidden" not in hits
            release.set()
            request("a", "read", tab=tab)
            read = request("b", "snapshot", tab=tab)
            assert read["waited_ms"] > 0, read
            request("a", "reload", tab_id=tab)
            wait_for("paced reload", lambda: hits.count("/slow") == 2)
            entered.clear()
            release.clear()
            challenge = pool.submit(request, "a", "go", tab=tab, url=origin + "/slow-captcha?q=private-token")
            assert entered.wait(5)
            queued = pool.submit(request, "b", "open", url=origin + "/forbidden")
            time.sleep(.5)
            release.set()
            for future in [challenge, queued]:
                blocked = future.result()
                assert blocked["status"] == "blocked" and blocked["reason"] == "verification", blocked
                assert blocked["url"] == origin and blocked["until_unix_seconds"] > time.time(), blocked
            assert "/forbidden" not in hits
            assert request("b", "reload", tab_id=tab)["status"] == "blocked"
            assert "private-token" not in call("tabs", session="a", mine=True)["text"]
            assert "private-token" not in call("list_tabs")["text"]
            # A normal tab in the isolated runner profile remains fully usable.
            call("navigate", tab_id=personal, url=origin + "/personal")
            wait_for("personal tab unaffected", lambda: "Ordinary article" in call("get_page_text", tab_id=personal)["text"])
            call("navigate", tab_id=personal, url=restore)
            wait_for("personal tab restored", lambda: "Tachyon page 1" in call("get_page_text", tab_id=personal)["text"])
            for path, reason in [("limit", "http_429"), ("traffic", "unusual_traffic"), ("consent", "consent")]:
                request("b", "clear_site_block", host="127.0.0.1", reason="Reviewed synthetic fixture")
                info = request("a", "open", url=f"{origin}/{path}?key=private-token")
                assert info["status"] == "blocked" and info["reason"] == reason, info
            request("b", "clear_site_block", host="127.0.0.1", reason="Reviewed synthetic consent")
            late = request("a", "open", url=origin + "/late?key=private-token")["tab"]
            call("evaluate", session="a", tab=late, script="document.title = 'Captcha'")
            assert request("a", "read", tab=late, structured=True)["status"] == "blocked"
            request("b", "clear_site_block", host="127.0.0.1", reason="Reviewed late challenge")
            legacy = request("b", "navigate", tab_id=late, url=origin + "/limit?key=private-token")
            assert legacy["reason"] == "http_429", legacy
            assert "/forbidden" not in hits
            print("Agent pacing, load exclusion, queue cancellation, private blocks and personal tab passed", flush=True)
        finally:
            release.set()
            call("cleanup", session="a")
            call("cleanup", session="b")
            server.shutdown()
