"""Exercise the browser's shared site budget against loopback only."""
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from contextlib import contextmanager
import json
from threading import Event, Thread
import time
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
    entered, release, take_over = Event(), Event(), Event()
    personal_response = Event()
    dismiss_popup = Event()
    provider = b'<script type="application/json" src="/cdn-cgi/challenge-platform/h/g/orchestrate/chl_page/v1"></script>'
    hits = []

    class Pages(BaseHTTPRequestHandler):
        def do_GET(self):
            path = self.path.partition("?")[0]
            hits.append(path)
            if path.startswith("/slow"):
                entered.set()
                release.wait(10)
            if path == "/signal":
                take_over.wait(5)
            if path == "/dismiss-popup":
                dismiss_popup.wait(5)
            if path == "/canvas-link":
                if not personal_response.wait(10):
                    return
                path = "/manual"
            if path.startswith("/redirect/"):
                self.send_response(302)
                self.send_header("Location", origin + path.removeprefix("/redirect") + "?q=private-token#private-fragment")
                self.end_headers()
                return
            self.send_response({"/limit": 429, "/denied": 403, "/denied-challenge": 403,
                                "/denied-prompt": 403}.get(path, 200))
            self.send_header("Content-Type", "text/html")
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write({
                "/slow-captcha": b"<title>Captcha</title><h1>Complete the puzzle</h1>private-token",
                "/slow-timeout": b"<h1>Sign in to confirm you're not a bot</h1>",
                "/denied": b"<title>Access denied</title><h1 id=login>Sign in to view this private page</h1>",
                "/denied-challenge": provider,
                "/denied-prompt": b"<h1>Verify you are human</h1>" + provider,
                "/consent": b"<title>Consent</title><dialog open>Accept all cookies</dialog>",
                "/captcha-article": b"<title>CAPTCHA Explained</title><h1>CAPTCHA Explained</h1>",
                "/compare": b"<h1>Drag the slider to compare the images</h1><input type=range>",
                # srcdoc keeps the visible provider iframe entirely local.
                "/form": b"""<form><label>Email<input type=email></label>
                    <iframe src="https://www.google.com/recaptcha/api2/anchor" srcdoc="I'm not a robot"></iframe>
                    <button>Subscribe</button></form>""",
                "/frames": b'<iframe srcdoc="Ready"></iframe><img src="/slow-resource">',
                "/security": b"<title>Security Check Settings</title><p>Security Check Settings</p>",
                "/bot": b"<h1>Sign in to confirm you're not a bot</h1>",
                "/challenge": b"<form id=captcha-form><p>Challenge</p></form>",
                "/challenge-prompt": b"<form id=captcha-form><p>Complete the CAPTCHA</p></form>",
                "/subframe": b'<title>Article</title><iframe src="/denied"></iframe>',
                "/provider": provider,
                "/provider-prompt": b"<h1>Verify you are human</h1>" + provider,
                "/takeover": b"""<img src="/slow-image"><script>
                    const timer = setInterval(() => {
                      if (!window.__tachyonInteraction) return;
                      clearInterval(timer);
                      fetch('/signal').then(() => {
                        window.__tachyonInteraction('1');
                        setTimeout(() => location.href = 'http://localhost:' + location.port + '/manual', 150);
                      });
                    }, 25);
                    </script>""",
                "/manual": b"<title>Personal document</title><h1>Sign in to confirm you're not a bot</h1>",
                "/personal-popup": b"""<title>Personal popup</title>
                    <script>fetch('/dismiss-popup').then(() => window.close())</script>""",
                "/traffic": b"<h1>Unusual traffic from your computer network</h1>",
            }.get(path, b"<title>Local fixture</title><p>Ordinary article about CAPTCHA systems</p>"))

        def log_message(self, *args):
            pass

    def request(session, name, **args):
        data = json.dumps({"jsonrpc": "2.0", "id": 8, "method": "tools/call",
                           "params": {"name": name, "_meta": credentials(session),
                                      "arguments": args}}).encode()
        with urlopen(Request(endpoint, data=data), timeout=15) as response:
            result = json.load(response)["result"]
        info = json.loads(result["content"][0]["text"])
        assert "private-token" not in str(result) and "private-fragment" not in str(result), result
        if result.get("isError") and "tool_errors" not in info:
            assert result["structuredContent"] == info, result
        return info

    with ThreadingHTTPServer(("127.0.0.1", 0), Pages) as server, ThreadPoolExecutor() as pool:
        Thread(target=server.serve_forever, daemon=True).start()
        origin = f"http://127.0.0.1:{server.server_port}"
        other = origin.replace("127.0.0.1", "localhost")

        def popup(opener, path):
            call("evaluate", session="a", tab=opener, script=f"window.open('{origin}/{path}'); true")

        def cancelled(future):
            try:
                future.result(timeout=5)
                raise AssertionError("A waiting navigation followed the user into a personal page")
            except RuntimeError as err:
                assert "Tab changed while waiting" in str(err), err

        def personal_has(text):
            # With the two-view limit, opening and closing a popup can discard
            # the original view. The first legacy read starts its restoration.
            try:
                return text in call("get_page_text", tab_id=personal)["text"]
            except RuntimeError as err:
                if str(err) == "get_page_text failed: Tab is loading; try again in a moment":
                    return False
                raise

        try:
            tab = request("a", "open", url=origin + "/slow", wait=False)["tab"]
            assert entered.wait(5)
            # Even after the minimum interval expires, the second session cannot load.
            queued = pool.submit(request, "b", "open", url=origin + "/forbidden")
            visitor = pool.submit(request, "b", "check", url=origin + "/forbidden", visitor=True)
            paced = queued.result(timeout=5)
            assert paced["status"] == "paced" and paced["waited_ms"] >= 1700, paced
            paced = visitor.result(timeout=5)
            assert paced["status"] == "paced" and paced["waited_ms"] >= 1700, paced
            assert "/forbidden" not in hits
            rejected = request("b", "open", url=other + "/redirect/forbidden")
            assert rejected["status"] == "paced" and "/forbidden" not in hits, (rejected, hits)
            release.set()
            request("a", "read", tab=tab)
            read = request("a", "snapshot", tab=tab)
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
            # A caller must be refused before pacing can reveal the target host,
            # return its block or spend the owner's next admission.
            for name, args in [("read", {"tab": tab}), ("reload", {"tab_id": tab}),
                               ("get_page_text", {"tab_id": tab})]:
                try:
                    call(name, session="b", **args)
                    raise AssertionError(f"Another session reached {name}")
                except RuntimeError as err:
                    assert str(err) == f"{name} failed: Use a tab opened by this session", err
            try:
                call("clear_site_block", host="127.0.0.1", reason="Unsigned fixture",
                     meta={"tachyon/session": credentials("a")["tachyon/session"]})
                raise AssertionError("An unsigned caller cleared the pause")
            except RuntimeError as err:
                assert "This Tachyon MCP bridge is outdated" in str(err), err
            assert request("a", "reload", tab_id=tab)["status"] == "blocked"
            assert request("a", "wait", tab=tab, verbose=True)["status"] == "blocked"
            rejected = request("b", "open", url=other + "/redirect/forbidden")
            assert rejected["status"] == "blocked", rejected
            opener = request("a", "open", url=other + "/opener")["tab"]
            popup(opener, "forbidden")
            assert "private-token" not in call("tabs", session="a", mine=True)["text"]
            assert "private-token" not in call("list_tabs", session="a")["text"]
            for tool, field in [("tabs", "tab"), ("list_tabs", "tab_id")]:
                listing = json.loads(call(tool, session="b")["text"])
                row = next(t for t in listing["tabs"] if t[field] == tab)
                assert not {"blocked", "url", "title", "dialog"}.intersection(row), row
            print("Foreign page requests and unsigned clear refused before site pacing", flush=True)
            # A normal tab in the isolated runner profile remains fully usable.
            call("navigate", tab_id=personal, url=origin + "/personal")
            wait_for("personal tab unaffected", lambda: personal_has("Ordinary article"))
            popup(personal, "personal-popup")
            wait_for("personal popup on paused host", lambda: "/personal-popup" in hits, 5)
            # close_tab never closes a personal tab, so the synthetic popup closes itself.
            child = wait_for("personal popup loaded", lambda: next((
                t["tab_id"] for t in json.loads(call("list_tabs")["text"])["tabs"]
                if t.get("url", "").endswith("/personal-popup") and t.get("title") == "Personal popup"
            ), None), 5)
            dismiss_popup.set()
            wait_for("personal popup closed", lambda: all(
                t["tab_id"] != child for t in json.loads(call("list_tabs")["text"])["tabs"]), 5)
            assert "/forbidden" not in hits, hits
            call("navigate", tab_id=personal, url=restore)
            wait_for("personal tab restored", lambda: personal_has("Tachyon page 1"))
            for path, reason in [("limit", "http_429"), ("denied-challenge", "verification"), ("traffic", "unusual_traffic"),
                                 ("bot", "verification"), ("challenge", "verification"), ("provider", "verification"),
                                 ("denied-prompt", "verification"), ("challenge-prompt", "verification"),
                                 ("provider-prompt", "verification"),
                                 ("consent", "consent")]:
                request("b", "clear_site_block", host="127.0.0.1", reason="Reviewed synthetic fixture")
                info = request("a", "open", url=f"{origin}/{path}?key=private-token")
                assert info["status"] == "blocked" and info["reason"] == reason, info
            request("b", "clear_site_block", host="127.0.0.1", reason="Reviewed synthetic consent")
            login = request("a", "open", url=origin + "/denied?key=private-token#private-fragment")
            assert login["status"] == "forbidden" and login["reason"] == "http_403", login
            assert login["url"] == origin and "until_unix_seconds" not in login, login
            assert request("a", "read", tab=login["tab"])["status"] == "forbidden"
            public = request("b", "open", url=origin + "/public")
            assert "tab" in public and "/public" in hits, (public, hits)
            try:
                call("navigate", session="b", tab_id=public["tab"], url="   ")
                raise AssertionError("An empty navigation was accepted")
            except RuntimeError as err:
                assert "URL is empty" in str(err), err
            assert request("b", "navigate", tab_id=public["tab"], url=origin + "/denied")["status"] == "forbidden"
            retry = request("a", "go", tab=login["tab"], url=origin + "/public")
            assert "tool_errors" not in retry and "status" not in retry and hits.count("/public") == 2, retry
            for path in ["captcha-article", "security", "subframe", "compare", "form"]:
                article = request("a", "open", url=f"{origin}/{path}")
                assert "tab" in article and "status" not in article and "tool_errors" not in article, article
            late = request("a", "open", url=origin + "/late?key=private-token#private-fragment")["tab"]
            request("a", "wait", tab=late, verbose=True)
            call("evaluate", session="a", tab=late, script="document.body.innerText = \"Sign in to confirm you're not a bot\"")
            assert request("a", "read", tab=late, structured=True)["status"] == "blocked"
            request("b", "clear_site_block", host="127.0.0.1", reason="Reviewed late challenge")
            legacy = request("a", "navigate", tab_id=late, url=origin + "/limit?key=private-token")
            assert legacy["reason"] == "http_429", legacy
            assert "/forbidden" not in hits
            request("b", "clear_site_block", host="127.0.0.1", reason="Reviewed synthetic limit")
            time.sleep(.4)
            popup(opener, "allowed-popup")
            wait_for("admitted agent popup", lambda: "/allowed-popup" in hits, 5)
            time.sleep(.4)
            entered.clear()
            release.clear()
            redirect = pool.submit(request, "a", "open", url=other + "/redirect/slow-final")
            assert entered.wait(5), hits
            assert request("b", "open", url=origin + "/forbidden")["status"] == "paced"
            release.set()
            assert "tab" in redirect.result() and "/forbidden" not in hits

            entered.clear()
            release.clear()
            timeout = request("a", "open", url=origin + "/slow-timeout?key=private-token", timeout=600)
            assert "Timed out" in str(timeout) and entered.wait(5), (timeout, hits)
            paced = request("b", "open", url=origin + "/after-timeout")
            assert paced["status"] == "paced" and "/after-timeout" not in hits, (paced, hits)
            release.set()
            blocked = request("b", "open", url=origin + "/after-timeout")
            assert blocked["status"] == "blocked" and blocked["reason"] == "verification", blocked
            assert "/after-timeout" not in hits, hits
            request("b", "clear_site_block", host="127.0.0.1", reason="Reviewed timed-out challenge")
            assert "tab" in request("b", "open", url=origin + "/after-timeout")
            call("close_tab", session="a", tab_id=timeout["tab"])

            # A child frame neither inherits nor replaces the top-level load.
            assert request("b", "open", url=other + "/provider")["status"] == "blocked"
            entered.clear()
            release.clear()
            frames = request("a", "open", url=origin + "/frames", wait=False)["tab"]
            assert entered.wait(5), hits

            def child_frame():
                tree = call("devtools", session="a", tab=frames, method="Page.getFrameTree", all_blocks=True)
                return json.loads(tree[1]["text"])["frameTree"].get("childFrames")

            child_id = wait_for("child frame", child_frame, 5)[0]["frame"]["id"]
            blocked = request("a", "devtools", tab=frames, method="Page.navigate",
                              params={"frameId": child_id, "url": other + "/forbidden"})
            assert blocked["status"] == "blocked" and blocked["host"] == "localhost", blocked
            assert "/forbidden" not in hits
            request("b", "clear_site_block", host="localhost", reason="Reviewed child destination")
            call("devtools", session="a", tab=frames, method="Page.navigate",
                 params={"frameId": child_id, "url": other + "/child"})
            wait_for("child navigation", lambda: "/child" in hits, 5)
            assert request("b", "open", url=origin + "/forbidden")["status"] == "paced"
            assert "/forbidden" not in hits
            assert "tab" in request("b", "open", url=other + "/after-child")
            release.set()
            call("close_tab", session="a", tab_id=frames)

            entered.clear()
            release.clear()
            manual = request("a", "open", url=origin + "/takeover", wait=False, activate=True)["tab"]
            assert entered.wait(5), hits
            waiting = pool.submit(call, "navigate", session="a", tab_id=manual, url=origin + "/forbidden")
            time.sleep(.25)
            take_over.set()
            cancelled(waiting)
            wait_for("replacement after human input", lambda: "/manual" in hits, 5)
            wait_for("personal document", lambda: any(t["tab_id"] == manual and t["title"] == "Personal document"
                     and t["important"] for t in json.loads(call("list_tabs", session="a")["text"])["tabs"]), 5)
            release.set()
            assert "tab" in request("b", "open", url=origin + "/after-takeover")
            assert "tab" in request("b", "open", url=other + "/personal-host")
            assert "/forbidden" not in hits
            close_as_tim(call, "a", manual, log.parent, wait_for)

            # Canvas review input keeps the editor alive but any subsequent
            # personal page must bypass pacing, even if it looks like a bot wall.
            entered.clear()
            release.clear()
            blocker = request("b", "open", url=other + "/slow-canvas", wait=False)["tab"]
            assert entered.wait(5), hits
            board = request("a", "canvas", title="Review", html="<p>Local canvas</p>", activate=True)["tab"]
            call("execute_js", session="a", tab_id=board, script="window.__tachyonInteraction('1'); true")
            wait_for("Canvas interaction", lambda: any(t["tab_id"] == board and t["important"]
                     for t in json.loads(call("list_tabs", session="a")["text"])["tabs"]), 5)
            waiting = pool.submit(call, "navigate", session="a", tab_id=board, url=other + "/forbidden")
            time.sleep(.25)
            assert not waiting.done(), "Navigation should be waiting behind the held page"
            call("execute_js", session="a", tab_id=board, script=f"setTimeout(() => location.href = '{origin}/canvas-link', 50); true")
            wait_for("personal request from Canvas", lambda: "/canvas-link" in hits, 5)
            release.set()
            cancelled(waiting)
            personal_response.set()
            wait_for("personal page replacing Canvas", lambda: any(t["tab_id"] == board and
                     t["title"] == "Personal document" for t in json.loads(call("list_tabs", session="a")["text"])["tabs"]), 5)
            assert "/forbidden" not in hits
            call("close_tab", session="b", tab_id=blocker)
            after_canvas = request("b", "open", url=origin + "/after-canvas")
            assert "status" not in after_canvas and "/after-canvas" in hits, (after_canvas, hits)
            close_as_tim(call, "a", board, log.parent, wait_for)
            call("activate_tab", tab_id=personal)

            search = request("a", "open", url="http://www.google.zz/search?q=private-token")
            assert search["title"] == "Regional search fixture", search
            assert request("a", "scroll", tab=search["tab"])["status"] == "scroll_refused"
            immediate = request("b", "open", url="http://www.google.zz/search", queue_timeout_ms=0)
            assert immediate["status"] == "paced" and immediate["waited_ms"] < 1000, immediate
            assert request("b", "open", url="http://www.google.zz/search")["status"] == "paced"
            # An agent can switch a guardrail off for its own session; it is logged and listed.
            reason = "Smoke test of the guardrail switch"
            listed = request("a", "guardrails", off=["sensitive_scroll"], reason=reason)
            assert any(g["id"] == "sensitive_scroll" and g["off"] for g in listed["guardrails"]), listed
            scrolled = request("a", "scroll", tab=search["tab"], y=200)
            assert scrolled.get("status") != "scroll_refused", scrolled
            switched = request("b", "browser_status")["guardrails_off"]
            assert any(o["guardrail"] == "sensitive_scroll" and o["reason"] == reason for o in switched), switched
            wait_for("guardrail switch logged", lambda: f"switched the sensitive_scroll guardrail off: {reason}"
                     in log.read_text(encoding="utf-8", errors="replace"), 5)
            request("a", "guardrails", on=["sensitive_scroll"])
            assert request("a", "scroll", tab=search["tab"])["status"] == "scroll_refused"
            trace = log.read_text(encoding="utf-8", errors="replace")
            assert "private-token" not in trace and "private-fragment" not in trace
            print("Agent pacing, redirects, 403 scope, timeout exclusion, Canvas and tab takeover, regional search, guardrail switch and redaction passed", flush=True)
        finally:
            dismiss_popup.set()
            personal_response.set()
            take_over.set()
            release.set()
            call("cleanup", session="a")
            call("cleanup", session="b")
            server.shutdown()
