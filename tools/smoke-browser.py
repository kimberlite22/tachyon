"""Exercise only the packaged browser on an isolated GitHub Actions runner."""
import base64
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from functools import partial
import hashlib
import hmac
import json
import os
from http.cookies import SimpleCookie
from http.server import BaseHTTPRequestHandler, SimpleHTTPRequestHandler, ThreadingHTTPServer
import re
import socketserver
import statistics
import struct
from pathlib import Path
import subprocess
import sys
import tempfile
import time
from threading import Thread
from urllib.request import Request, urlopen
from urllib.parse import urlsplit

_report_server_error = socketserver.BaseServer.handle_error


def _handle_server_error(server, request, client_address):
    # The browser may drop a fixture connection before the answer is written.
    error = sys.exc_info()[1]
    if isinstance(error, ConnectionError):
        print(f"Fixture server: the browser dropped a connection ({type(error).__name__})", flush=True)
    else:
        _report_server_error(server, request, client_address)


# Covers every fixture server here and in smoke_pacing.py.
socketserver.BaseServer.handle_error = _handle_server_error


OTHER_SESSION_FIELDS = {"tab", "owner", "mine", "loading", "loaded", "working", "suspended", "limited"}


@contextmanager
def serve(handler):
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
        runner = Thread(target=server.serve_forever, daemon=True)
        runner.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}"
        finally:
            server.shutdown()
            runner.join()


# It changes too often for the save a Canvas makes once its changes pause.
COUNTING_CANVAS = """<div id="count" data-canvas-id="count" data-canvas-json="0"></div>
    <span id="began" data-canvas-state="began">0</span>
    <script>
    const box=document.querySelector('#count');
    addEventListener('canvasrestore',()=>{document.querySelector('#began').textContent=box.dataset.canvasJson});
    setInterval(()=>{
      box.dataset.canvasJson=String(Number(box.dataset.canvasJson)+1);
      dispatchEvent(new Event('canvaschange'));
    },50);
    </script>"""


def counted(call, tab, least, wait_for):
    """What an open `COUNTING_CANVAS` counted to, once that is at least `least`."""
    def count():
        found = json.loads(call("canvas", session="automatic", tab=tab)["text"])
        editor, = found["health"]["editors"]
        return int(editor["json"]) >= least and editor["json"]
    return int(wait_for("the Canvas to count on", count, 10))


def wait_for_process(process, description, check, timeout=30, *, on_timeout=None):
    until = time.monotonic() + timeout
    while time.monotonic() < until:
        if process.poll() is not None:
            raise RuntimeError(f"Exited during {description}: {process.returncode:#x}")
        if result := check():
            return result
        time.sleep(.2)
    if on_timeout:
        on_timeout()
    raise RuntimeError(f"Timeout waiting for {description}")


def credentials_for(root, thread):
    session = hashlib.sha256(thread.encode()).hexdigest()[:24]
    key = (root / "mcp-session.key").read_bytes()
    proof = hmac.digest(key, session.encode(), "sha256")
    return {"tachyon/session": session, "tachyon/sessionProof": base64.b64encode(proof).decode()}


def http_call(endpoint, name, args, meta, timeout=12):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                       "params": {"name": name, "arguments": args, "_meta": meta}}).encode()
    started = time.monotonic()
    stage = "waiting for response headers"
    try:
        with urlopen(Request(endpoint, data=body, headers={"Content-Type": "application/json"}),
                     timeout=timeout) as response:
            stage = "reading response body"
            reply = json.load(response)
    except Exception as error:
        if sys.platform == "linux" and name == "screenshot":
            subprocess.run(["xwininfo", "-root", "-tree"], timeout=4)
        elapsed = time.monotonic() - started
        raise RuntimeError(f"{name} request failed ({type(error).__name__}) after {elapsed:.2f}s "
                           f"{stage} (socket timeout {timeout}s)") from None
    if "error" in reply:
        raise RuntimeError(f"{name} protocol error: {reply['error']['message']}")
    result = reply["result"]
    if result.get("isError"):
        raise RuntimeError(f"{name} failed: {result['content'][0]['text']}")
    return result["content"]


def assert_refused(call, name, *, message, **args):
    try:
        call(name, **args)
    except RuntimeError as error:
        assert message in str(error), error
    else:
        raise AssertionError(f"{name} unexpectedly succeeded")


def native_exchange(root, session, name, args, timeout=90):
    bridge = Path(__file__).with_name("tachyon-mcp-bridge.mjs").resolve()
    messages = [
        {"id": 1, "method": "initialize", "params": {"clientInfo": {"name": "Smoke"}}},
        {"id": 2, "method": "tools/list"},
        {"id": 3, "method": "tools/call", "params": {"name": name, "arguments": args}},
    ]
    run = subprocess.run(["node", str(bridge)], text=True, capture_output=True, timeout=timeout, check=True,
                         input="\n".join(json.dumps(dict(m, jsonrpc="2.0")) for m in messages) + "\n",
                         env={**os.environ, "TACHYON_DATA": str(root), "TACHYON_SESSION": session,
                              "TACHYON_MCP": "native"})
    replies = {}
    for reply in map(json.loads, run.stdout.splitlines()):
        if "error" in reply:
            raise RuntimeError(f"{name} protocol error: {reply['error']['message']}")
        if "id" in reply:
            replies[reply["id"]] = reply["result"]
    return replies


def native_content(root, session, name, **args):
    reply = native_exchange(root, session, name, args)[3]
    assert not reply.get("isError"), str(reply)[:1500]
    return reply["content"]


def resource_samples(root):
    text = (root / "tachyon.log").read_text(encoding="utf-8", errors="replace")
    return re.findall(r"memory: browser (\d+) MB in (\d+) processes, CPU ([\d.]+) ms/s", text)


def summarize_samples(samples):
    return (statistics.median(int(mb) for mb, _, _ in samples),
            statistics.mean(float(cpu) for _, _, cpu in samples))


def cdp_input(root, target, commands, timeout):
    subprocess.run(["node", "--input-type=module", "-e", """
        import { once } from 'node:events';
        const [port, selector, commands] = process.argv.slice(1);
        const targets = await (await fetch('http://127.0.0.1:' + port + '/json/list')).json();
        const fields = Object.entries(JSON.parse(selector));
        const page = targets.find(t => fields.every(([key, value]) => t[key] === value));
        if (!page) throw Error('Missing CDP target ' + selector);
        const ws = new WebSocket(page.webSocketDebuggerUrl);
        await once(ws, 'open');
        try {
            let id = 0;
            for (const [method, params] of JSON.parse(commands)) {
                if (params.timestamp === "queued") params.timestamp = (Date.now() - 34) / 1000;
                ws.send(JSON.stringify({id: ++id, method, params}));
                while (true) {
                    const [event] = await once(ws, 'message');
                    const reply = JSON.parse(event.data);
                    if (reply.id !== id) continue;
                    if (reply.error) throw Error(method + ': ' + reply.error.message);
                    if (reply.result?.exceptionDetails) throw Error(JSON.stringify(reply.result.exceptionDetails));
                    break;
                }
            }
        } finally { ws.close(); }
    """, (root / "cdp-port.txt").read_text().strip(), json.dumps(target), json.dumps(commands)],
                   check=True, timeout=timeout)


def check_charts(root, request):
    page = root / "charts.html"
    page.write_text("""<!doctype html><title>Chart fixtures</title>
        <style>body{height:2000px}h2{margin:0}svg,canvas{display:block}
        [role=tooltip]{position:fixed;top:10px;left:8px;pointer-events:none}</style>
        <input id="keep"><section id="panel"><h2>Retention</h2>
        <span class="filter">Shorts</span> <span id="dates">Last week</span>
        <svg width="300" height="140" viewBox="0 0 300 140">
          <g transform="translate(48 12)">
            <g class="x axis" text-anchor="middle">
              <g class="tick" transform="translate(0 100)"><text y="19">0:00</text></g>
              <g class="tick" transform="translate(100 100)"><text y="19">0:10</text></g>
              <g class="tick" transform="translate(200 100)"><text y="19">0:20</text></g>
            </g>
            <g data-axis="y" text-anchor="end">
              <g class="tick" transform="translate(0 0)"><text x="-5" y="5">100%</text></g>
              <g class="tick" transform="translate(0 50)"><text x="-5" y="5">50%</text></g>
              <g class="tick" transform="translate(0 100)"><text x="-5">0%</text></g>
            </g>
            <g data-series="Views">
              <path d="M0 10 l100 30 100 35" fill="none" stroke="blue"/>
              <circle cx="100" cy="40" r="3" data-x="0:10" data-value="59.95%"/>
              <circle cx="200" cy="75" r="3" aria-label="0:20, 25.1%"/>
            </g>
            <polyline points="0,90 100,20 200,50" fill="none" stroke="red"/>
            <rect id="plot" width="200" height="100" fill="transparent"/>
          </g>
        </svg></section>
        <canvas width="200" height="70"></canvas><div role="tooltip" hidden></div>
        <script>
        const canvas = document.querySelector('canvas'), ctx = canvas.getContext('2d');
        ctx.moveTo(0,5); ctx.lineTo(200,63); ctx.stroke();
        const tip = document.querySelector('[role=tooltip]');
        let moves = 0, leaves = 0, clicks = 0, mode = '', override = null;
        document.addEventListener('click', () => clicks++);
        for (const chart of [document.querySelector('#plot'),canvas]) {
          chart.addEventListener('mousemove', e => {
            moves++;
            const i = Math.round((e.clientX - chart.getBoundingClientRect().left) / 100);
            const show = () => {
              tip.innerHTML = override ?? (chart === canvas ? '<b>Day ' + (i+1) + '</b> ' + (8-i) + ' views' :
                ['0:00 90%', '0:10 59.95%', '0:20 25.1%'][i]);
              tip.hidden = false;
            };
            // Frame four lands during the next sample if it follows a timeout.
            if (mode === 'reuse' && i) tip.hidden = false;
            else if (mode === 'delayed') {
              if (!i) requestAnimationFrame(() => requestAnimationFrame(() =>
                requestAnimationFrame(() => requestAnimationFrame(show))));
            } else requestAnimationFrame(show);
          });
          chart.addEventListener('mouseleave', () => { leaves++; tip.hidden = true; });
        }
        document.querySelector('#keep').focus();
        window.probe = () => [document.activeElement.id, scrollY, moves, leaves, clicks, tip.hidden,
                              document.querySelector(':hover')?.localName ?? 'none'];
        </script>""", encoding="utf-8")
    tab = json.loads(request("charts", "open", url=page.as_uri())[0]["text"])["tab"]

    def read(name, **args):
        return json.loads(request("charts", name, tab=tab, **args)[1]["text"])

    before = read("evaluate", script="probe()")
    result = read("chart", selector="#panel", ready={"text": "Shorts"},
                  report={"filters": ".filter", "date_range": "#dates"})
    assert result["status"] == "ok" and result["heading"] == "Retention", result
    assert result["report"]["filters"] == ["Shorts"] and result["report"]["date_range"] == ["Last week"]
    assert [t["value"] for t in result["ticks"]["x"]] == ["0:00", "0:10", "0:20"]
    series = result["series"][0]
    assert series["name"]["value"] == "Views" and len(series["points"]) == 5, result
    _, estimate, _, data, aria = series["points"]
    assert estimate["x"] == {"value": 10, "source": "position", "unit": "s", "exact": False}, result
    assert estimate["y"] == {"value": 60, "source": "position", "unit": "%", "exact": False}
    assert data["pixel"] == estimate["pixel"]
    assert data["y"] == {"value": "59.95%", "source": "data-value", "exact": True}
    assert aria["y"] == {"value": "25.1%", "source": "aria-label", "exact": True}
    line = result["series"][1]
    assert line["name"] is None and [p["y"]["value"] for p in line["points"]] == [10, 80, 50], line
    assert read("chart", selector="canvas")["status"] == "unsupported"
    assert read("evaluate", script="probe()") == before
    svg = read("chart_hover", selector="#panel", plot="#plot", x_values=[8, "0:20", 30])
    a, b, outside = svg["samples"]
    assert a["requested"] == 8 and a["actual_x"]["value"] == "0:10", svg
    assert a["tooltip"] == {"value": "0:10 59.95%", "source": "tooltip", "exact": True}
    assert b["actual_x"]["value"] == "0:20" and outside["status"] == "unsupported"
    canvas = read("chart_hover", selector="canvas", count=3, tooltip_x="b")
    assert [s["actual_x"]["value"] for s in canvas["samples"]] == ["Day 1", "Day 2", "Day 3"], canvas
    missing = read("chart_hover", selector="canvas", positions=[0.6])
    assert missing["status"] == "unsupported" and missing["samples"][0]["actual_x"] is None, missing
    after = read("evaluate", script="probe()")
    assert after == [*before[:2], 6, 6, 0, True, before[-1]], (before, after)
    read("evaluate", script="tip.hidden = false; true")
    stale = read("chart_hover", selector="canvas", count=1, tooltip_x="b")
    assert stale["status"] == "unsupported" and "tooltip" not in stale["samples"][0], stale
    assert read("evaluate", script="probe()")[2] == 6
    read("evaluate", script="tip.hidden = true; true")
    for label in ["Monday, average duration 2:30", "Monday, average duration 0:10",
                  "2:30 25%", "0" * 161 + ":10 25%"]:
        read("evaluate", script=f"override = {json.dumps(label)}; true")
        ambiguous = read("chart_hover", selector="#plot", count=1)
        row = ambiguous["samples"][0]
        assert row["status"] == "unsupported" and row["actual_x"] is None, ambiguous
        assert row["tooltip"]["value"] == label, ambiguous
    read("evaluate", script="override = null; mode = 'reuse'; true")
    reused = read("chart_hover", selector="canvas", count=2, tooltip_x="b")
    first, second = reused["samples"]
    assert first["actual_x"]["value"] == "Day 1", reused
    assert second["status"] == "unsupported" and "tooltip" not in second, reused
    read("evaluate", script="mode = 'delayed'; moves = leaves = 0; true")
    delayed = read("chart_hover", selector="canvas", count=2, tooltip_x="b")
    assert [s["requested"] for s in delayed["samples"]] == [0, 1], delayed
    assert all(s["status"] == "unsupported" and "tooltip" not in s for s in delayed["samples"]), delayed
    late = read("evaluate", script="new Promise(done => requestAnimationFrame(() => "
                "done([moves, leaves, tip.innerText])))")
    assert late == [1, 1, "Day 1 8 views"], late
    request("charts", "close_tab", tab=tab)
    print("SVG chart estimates, exact labels, snapped hovers, canvas and pointer state passed", flush=True)


def tab_center(width, index, count):
    # The test profile has no pinned tabs. Match the strip's normal slot width.
    pitch = min(238, max(48, (width - 191) / count))
    return int(5 + (index + .5) * pitch)


def detach_linux_tab(index, count, wait_for):
    window = subprocess.check_output(["xdotool", "getactivewindow"], text=True).strip()
    geometry = subprocess.check_output(
        ["xdotool", "getwindowgeometry", "--shell", window], text=True)
    width = int(dict(line.split("=", 1) for line in geometry.splitlines())["WIDTH"])

    # Opening the menu over a live CEF page must give it keyboard focus.
    # A briefly mapped X11 popup can disappear again before Escape gets there.
    def active():
        result = subprocess.run(["xdotool", "getactivewindow"], text=True, capture_output=True, timeout=4)
        return result.stdout.strip()

    def focused_owned_menu():
        result = subprocess.run(["xdotool", "search", "--onlyvisible", "--name", "^Tachyon$"],
                                text=True, capture_output=True, timeout=4)
        menu = active()
        if menu not in result.stdout.splitlines():
            return False
        # The window manager can report a visible menu before winit receives
        # its first event and sets the owner. Require both before continuing.
        owner = subprocess.check_output(["xprop", "-id", menu, "WM_TRANSIENT_FOR"], text=True)
        return owner.strip().endswith(hex(int(window)))

    for dismiss in (["key", "Escape"], ["mousemove", "--window", window, "170", "390", "click", "1"]):
        subprocess.run(["xdotool", "mousemove", "--window", window, str(width - 24), "57",
                        "click", "1"], check=True, timeout=4)
        wait_for("the focused menu owned by the browser", focused_owned_menu, 8)
        menu = active()
        subprocess.run(["xdotool", *dismiss], check=True, timeout=4)
        wait_for("focus to return to the browser", lambda: active() == window, 8)
        assert "IsUnMapped" in subprocess.check_output(["xwininfo", "-id", menu], text=True)
    print("Focused menu dismissed with Escape and an outside click", flush=True)

    x = str(tab_center(width, index, count))
    subprocess.run(["xdotool", "mousemove", "--window", window, x, "20", "mousedown", "1",
                    "sleep", ".15", "mousemove", "--window", window, x, "160",
                    "sleep", ".85", "mouseup", "1"], check=True, timeout=10)
    return window


def rejoin_linux_tab(original, wait_for):
    # The window manager may focus the original window when mouse capture
    # ends. Identify the new window by its document and raise it for the drag.
    def moved_windows():
        result = subprocess.run(["xdotool", "search", "--onlyvisible", "--name", "^Tachyon - Page 1$"],
                                text=True, capture_output=True, timeout=4)
        return set(result.stdout.splitlines()) - {original}

    wait_for("the detached page window", lambda: len(moved_windows()) == 1, 8)
    detached, = moved_windows()
    subprocess.run(["xdotool", "windowactivate", "--sync", detached], check=True, timeout=5)
    # Drag the detached window by its only tab, then let go over the original strip.
    subprocess.run(["xdotool", "mousemove", "--window", detached, "105", "20",
                    "sleep", ".1", "mousedown", "1", "sleep", ".14",
                    "mousemove", "--window", detached, "105", "130", "sleep", ".4",
                    "mousemove", "--window", original, "316", "18", "sleep", ".55",
                    "mouseup", "1"], check=True, timeout=10)


def main_window(pid):
    window = int(subprocess.check_output([
        "pwsh", "-NoProfile", "-Command", f"(Get-Process -Id {pid}).MainWindowHandle.ToInt64()"
    ]))
    assert window
    return window


def post_key(user, hwnd, vk, scan, *, hold=0, pause=0):
    down = 1 | scan << 16
    assert user.PostMessageW(hwnd, 0x0100, vk, down)
    if hold:
        time.sleep(hold)
    assert user.PostMessageW(hwnd, 0x0101, vk, down | 3 << 30)
    if pause:
        time.sleep(pause)


def detach_windows_tab(pid, index, count, wait_for, call):
    """Drag a live tab in the runner's isolated window and track its native child."""
    import ctypes
    from ctypes import wintypes
    win = _Win32User()
    user = win._user
    window = main_window(pid)

    def width(hwnd):
        bounds = wintypes.RECT()
        assert user.GetClientRect(hwnd, ctypes.byref(bounds))
        return bounds.right

    parent_width = width(window)
    child = user.GetWindow(window, 5)  # GW_CHILD
    while child and (not user.IsWindowVisible(child) or width(child) < parent_width // 2):
        child = user.GetWindow(child, 2)  # GW_HWNDNEXT
    assert child, "No visible Chromium page window"

    # Minimize and restore the existing tab without recreating the renderer.
    # Check the browser's page visibility signal, not just the parent HWND.
    def frames():
        return int(call("execute_js", script="window.framesDrawn")["text"])

    call("execute_js", script="""
        window.framesDrawn = 0;
        function draw() { window.framesDrawn++; window.frame = requestAnimationFrame(draw); }
        window.frame = requestAnimationFrame(draw);
    """)
    wait_for("the animation to start", lambda: frames() >= 2, 6)
    assert user.PostMessageW(window, 0x0112, 0xF020, 0)  # SC_MINIMIZE
    time.sleep(.5)
    print("Minimized page", width(child), call("execute_js", script=
          "({state: document.visibilityState, width: innerWidth, frames: framesDrawn})")["text"], flush=True)
    if json.loads(call("execute_js", script="document.visibilityState")["text"]) != "hidden":
        time.sleep(.5)
        print("Minimized frame count after another half second", frames(), flush=True)
    wait_for("the minimized page to hide", lambda: json.loads(call(
        "execute_js", script="document.visibilityState")["text"]) == "hidden", 6)
    paused = frames()
    time.sleep(.5)
    assert frames() == paused, "Animation kept drawing while minimized"
    assert user.PostMessageW(window, 0x0112, 0xF120, 0)  # SC_RESTORE
    wait_for("the restored page to resume", lambda: json.loads(call(
        "execute_js", script="document.visibilityState")["text"]) == "visible", 6)
    wait_for("animation after restore", lambda: frames() > paused, 6)
    call("execute_js", script="cancelAnimationFrame(window.frame)")
    assert call("execute_js", script="window.detachMarker")["text"] == "81"
    print("Minimize hid the page and restore retained its state", flush=True)

    def popup():
        return next((h for h in win.popups(window) if 135 < width(h) < parent_width // 2), None)

    assert not popup()
    for msg, buttons in [(512, 0), (513, 1), (514, 0)]:
        assert user.PostMessageW(window, msg, buttons, (parent_width - 24) | (57 << 16))
        time.sleep(.1)
    wait_for("the owned menu over Chromium", popup, 8)
    assert user.PostMessageW(popup(), 16, 0, 0)  # WM_CLOSE
    wait_for("the menu to close", lambda: not popup(), 8)
    assert user.IsWindowVisible(child) and user.GetAncestor(child, 2) == window
    print("The owned menu opened and closed over the original Chromium page", flush=True)

    x = tab_center(parent_width, index, count)
    for msg, buttons, y in [(512, 0, 20), (513, 1, 20), (512, 1, 48),
                            (512, 1, 148), (514, 0, 148)]:
        assert user.PostMessageW(window, msg, buttons, x | (y << 16))
        time.sleep(.1)
    wait_for("the existing CEF child in another window",
             lambda: user.GetAncestor(child, 2) not in (None, window) and user.IsWindowVisible(child))
    detached = user.GetAncestor(child, 2)  # GA_ROOT
    assert detached and user.IsWindowVisible(detached)
    assert not user.GetWindow(detached, 4), "Detached browser window still has an owner"  # GW_OWNER
    print("Detached page has an independent top-level window", flush=True)
    # The closed menu is kept, hidden, and Windows never repaints a hidden window. Waiting for that
    # after the tab's animations would wake the UI thread at the monitor's rate from then on.
    wait_for("the UI thread to rest", lambda: win.wakes(window) < 40, 15)
    return lambda: user.PostMessageW(detached, 16, 0, 0)  # WM_CLOSE


SAVE_WM_COMMAND = 0x0111
SAVE_BM_CLICK = 0x00F5
SAVE_IDOK = 1
SAVE_RETRY_INTERVAL_S = 0.6


class _Win32User:
    """Typed user32 boundary for the isolated Windows smoke checks."""

    def __init__(self):
        import ctypes
        from ctypes import wintypes

        self._ctypes = ctypes
        self._wintypes = wintypes
        user = ctypes.WinDLL("user32", use_last_error=True)
        user.GetWindow.restype = user.GetAncestor.restype = wintypes.HWND
        user.GetWindow.argtypes = user.GetAncestor.argtypes = [wintypes.HWND, wintypes.UINT]
        user.GetClientRect.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.RECT)]
        user.MapVirtualKeyW.argtypes = [wintypes.UINT, wintypes.UINT]
        user.MapVirtualKeyW.restype = wintypes.UINT
        user.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
        user.GetWindowThreadProcessId.restype = wintypes.DWORD
        user.IsWindowVisible.argtypes = [wintypes.HWND]
        user.IsWindowVisible.restype = wintypes.BOOL
        user.IsWindowEnabled.argtypes = [wintypes.HWND]
        user.IsWindowEnabled.restype = wintypes.BOOL
        user.GetClassNameW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
        user.GetClassNameW.restype = ctypes.c_int
        user.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
        user.GetWindowTextW.restype = ctypes.c_int
        user.GetDlgItem.argtypes = [wintypes.HWND, ctypes.c_int]
        user.GetDlgItem.restype = wintypes.HWND
        user.GetDlgCtrlID.argtypes = [wintypes.HWND]
        user.GetDlgCtrlID.restype = ctypes.c_int
        user.GetParent.argtypes = [wintypes.HWND]
        user.GetParent.restype = wintypes.HWND
        user.GetForegroundWindow.argtypes = []
        user.GetForegroundWindow.restype = wintypes.HWND
        user.PostMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
        user.PostMessageW.restype = wintypes.BOOL
        self._enum_proc = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
        user.EnumWindows.argtypes = [self._enum_proc, wintypes.LPARAM]
        user.EnumWindows.restype = wintypes.BOOL
        user.EnumChildWindows.argtypes = [wintypes.HWND, self._enum_proc, wintypes.LPARAM]
        user.EnumChildWindows.restype = wintypes.BOOL
        self._user = user

    def _collect(self, enumerate_windows, *args):
        found = []

        @self._enum_proc
        def collect(hwnd, _):
            if hwnd:
                found.append(int(hwnd))
            return True

        success = enumerate_windows(*args, collect, 0)
        if not args and not success:
            raise self._ctypes.WinError(self._ctypes.get_last_error())
        return found

    def iter_windows(self):
        return self._collect(self._user.EnumWindows)

    def iter_children(self, hwnd):
        return self._collect(self._user.EnumChildWindows, hwnd)

    def popups(self, window):
        return (h for h in self.iter_windows() if self._user.GetWindow(h, 4) == window and self.is_visible(h))

    def wakes(self, hwnd, seconds=1):
        """How often a second the thread that owns this window ran, by Windows' own count."""
        process = self._wintypes.DWORD()
        thread = self._user.GetWindowThreadProcessId(hwnd, self._ctypes.byref(process))

        def switches():
            size = 1 << 20
            while True:
                buffer, used = self._ctypes.create_string_buffer(size), self._wintypes.ULONG()
                status = self._ctypes.WinDLL("ntdll").NtQuerySystemInformation(
                    5, buffer, size, self._ctypes.byref(used))  # SystemProcessInformation
                if not status:
                    break
                assert status & 0xFFFFFFFF == 0xC0000004, hex(status)  # STATUS_INFO_LENGTH_MISMATCH
                size = used.value + (1 << 18)
            data, at = buffer.raw, 0
            while struct.unpack_from("<Q", data, at + 0x50)[0] != process.value:
                following = struct.unpack_from("<I", data, at)[0]
                assert following, "Process not listed"
                at += following
            # SYSTEM_THREAD_INFORMATION: 80 bytes, thread id at 48, context switches at 64.
            rows = range(at + 0x100, at + 0x100 + 80 * struct.unpack_from("<I", data, at + 4)[0], 80)
            return next(struct.unpack_from("<I", data, row + 64)[0] for row in rows
                        if struct.unpack_from("<Q", data, row + 48)[0] == thread)

        before, started = switches(), time.monotonic()
        time.sleep(seconds)
        return (switches() - before) / (time.monotonic() - started)

    def owner_pid(self, hwnd):
        owner = self._wintypes.DWORD()
        self._user.GetWindowThreadProcessId(hwnd, self._ctypes.byref(owner))
        return int(owner.value)

    def is_visible(self, hwnd):
        return bool(self._user.IsWindowVisible(hwnd))

    def is_enabled(self, hwnd):
        return bool(self._user.IsWindowEnabled(hwnd))

    def class_name(self, hwnd):
        buf = self._ctypes.create_unicode_buffer(128)
        self._user.GetClassNameW(hwnd, buf, 128)
        return buf.value

    def window_text(self, hwnd):
        buf = self._ctypes.create_unicode_buffer(256)
        self._user.GetWindowTextW(hwnd, buf, 256)
        return buf.value

    def dlg_item(self, hwnd, ctrl_id):
        item = self._user.GetDlgItem(hwnd, ctrl_id)
        return int(item) if item else None

    def dlg_ctrl_id(self, hwnd):
        return int(self._user.GetDlgCtrlID(hwnd))

    def parent(self, hwnd):
        parent = self._user.GetParent(hwnd)
        return int(parent) if parent else None

    def foreground_hwnd(self):
        fg = self._user.GetForegroundWindow()
        return int(fg) if fg else None

    def post_message(self, hwnd, msg, wparam, lparam):
        self._ctypes.set_last_error(0)
        ok = bool(self._user.PostMessageW(hwnd, msg, wparam, lparam or 0))
        return ok, (0 if ok else int(self._ctypes.get_last_error()))


def _find_save_button(win, hwnd):
    """Return the IDOK control handle for a Save As dialog, even if nested."""
    button = win.dlg_item(hwnd, SAVE_IDOK)
    if button:
        return int(button)
    matches = []
    for child in win.iter_children(hwnd):
        if win.dlg_ctrl_id(child) == SAVE_IDOK:
            is_button = win.class_name(child).lower() == "button"
            visible = win.is_visible(child)
            enabled = win.is_enabled(child)
            matches.append((is_button, visible, enabled, int(child)))
    if not matches:
        return None
    matches.sort(key=lambda item: (item[0], item[1], item[2]), reverse=True)
    return matches[0][3]


def _post_save_action(win, hwnd, button, action):
    if action == "WM_COMMAND":
        target = win.parent(button) or hwnd
        return win.post_message(target, SAVE_WM_COMMAND, SAVE_IDOK, button)
    return win.post_message(button, SAVE_BM_CLICK, 0, 0)


def describe_save_dialogs(pid, win=None):
    """Inspect visible windows, dialogs, and buttons owned strictly by pid."""
    if win is None:
        win = _Win32User()
    fg = win.foreground_hwnd()
    fg_same_pid = bool(fg and win.owner_pid(fg) == pid)
    windows = []
    for hwnd in win.iter_windows():
        if win.owner_pid(hwnd) != pid or not win.is_visible(hwnd):
            continue
        cls = win.class_name(hwnd)
        title = win.window_text(hwnd)
        entry = {
            "hwnd": hex(hwnd),
            "class": cls,
            "title": title,
            "enabled": win.is_enabled(hwnd),
            "foreground": fg_same_pid and hwnd == fg,
        }
        if cls == "#32770":
            buttons = []
            for child in win.iter_children(hwnd):
                child_cls = win.class_name(child)
                ctrl_id = win.dlg_ctrl_id(child)
                if child_cls.lower() == "button" or ctrl_id == SAVE_IDOK:
                    buttons.append({
                        "hwnd": hex(child),
                        "id": ctrl_id,
                        "class": child_cls,
                        "text": win.window_text(child),
                        "enabled": win.is_enabled(child),
                        "visible": win.is_visible(child),
                        "parent": hex(win.parent(child) or 0),
                    })
            entry["buttons"] = buttons
        windows.append(entry)
    return {
        "pid": pid,
        "foreground_is_pid": fg_same_pid,
        "foreground_hwnd": hex(fg) if fg_same_pid else None,
        "windows": windows,
    }


def log_save_dialog_diagnostics(pid, win=None):
    """Log visible windows, dialogs, and buttons owned strictly by pid."""
    if sys.platform != "win32" and win is None:
        return
    try:
        info = describe_save_dialogs(pid, win=win)
        print("Save dialog diagnostics", json.dumps(info), flush=True)
    except Exception as err:
        print(f"Save dialog diagnostics failed for pid {pid}: {err}", flush=True)


def confirm_save(pid, attempts=None, retry_interval=SAVE_RETRY_INTERVAL_S, win=None, now=None):
    """Accept Save As only in the isolated Windows runner's own browser."""
    if win is None:
        win = _Win32User()
    current = time.monotonic() if now is None else now
    confirmed = False
    for hwnd in win.iter_windows():
        if win.owner_pid(hwnd) != pid or not win.is_visible(hwnd):
            continue
        if win.class_name(hwnd) != "#32770":
            continue
        title = win.window_text(hwnd)
        if "save" not in title.lower():
            continue
        state = attempts.setdefault(hwnd, {"count": 0, "last_time": None, "wait_note": None}) if attempts is not None else None
        if not win.is_enabled(hwnd):
            if state is not None and state["wait_note"] != "dialog-disabled":
                state["wait_note"] = "dialog-disabled"
                print(f"Save As dialog {hex(hwnd)} is disabled; waiting", flush=True)
            continue
        button = _find_save_button(win, hwnd)
        if not button:
            if state is not None and state["wait_note"] != "button-missing":
                state["wait_note"] = "button-missing"
                print(f"Save As dialog {hex(hwnd)} has no control ID {SAVE_IDOK}; waiting", flush=True)
            continue
        if not win.is_visible(button) or not win.is_enabled(button):
            if state is not None and state["wait_note"] != "button-not-ready":
                state["wait_note"] = "button-not-ready"
                print(f"Save As dialog {hex(hwnd)} button {hex(button)} is not ready; waiting", flush=True)
            continue
        if state is not None and state["last_time"] is not None and current - state["last_time"] < retry_interval:
            continue
        count = 0 if state is None else state["count"]
        # WM_COMMAND works without foreground focus on headless runners; alternate with BM_CLICK on retries.
        primary = "WM_COMMAND" if count % 2 == 0 else "BM_CLICK"
        fallback = "BM_CLICK" if primary == "WM_COMMAND" else "WM_COMMAND"
        action = primary
        ok, err = _post_save_action(win, hwnd, button, primary)
        if not ok:
            print(f"Failed to post {primary} to Save As dialog {hex(hwnd)} button {hex(button)} (error {err})", flush=True)
            action = fallback
            ok, err = _post_save_action(win, hwnd, button, fallback)
            if not ok:
                print(f"Failed to post {fallback} to Save As dialog {hex(hwnd)} button {hex(button)} (error {err})", flush=True)
        if state is not None:
            state["count"] = count + 1
            state["last_time"] = current
            state["wait_note"] = None
        if ok:
            verb = "Confirmed" if count == 0 else "Retried confirming"
            print(f"{verb} the Save As dialog via {action} (attempt={count + 1}, hwnd={hex(hwnd)}, button={hex(button)})", flush=True)
            confirmed = True
            break
    return confirmed


def wait_for_save(process, description, check, pid, save_attempts, *, timeout=15, modal_timeout=90, win=None, sleep=time.sleep, clock=time.monotonic):
    """Wait for a saved file, keeping alive while Windows opens a modal dialog (owner disabled)."""
    if win is None and sys.platform == "win32":
        win = _Win32User()
    owner = None
    if win is not None:
        try:
            owner = main_window(pid)
        except Exception:
            owner = None
    started = clock()
    dialog_seen_at = None
    logged_slow = False
    while True:
        if process.poll() is not None:
            raise RuntimeError(f"Exited during {description}: {process.returncode:#x}")
        if result := check():
            return result
        now = clock()
        has_dialog = bool(save_attempts)
        if not has_dialog and win is not None:
            has_dialog = any(
                win.owner_pid(h) == pid and win.is_visible(h) and win.class_name(h) == "#32770"
                for h in win.iter_windows()
            )
        if has_dialog and dialog_seen_at is None:
            dialog_seen_at = now
        if dialog_seen_at is not None:
            if now - dialog_seen_at >= timeout:
                break
        else:
            owner_disabled = False
            if win is not None and owner:
                try:
                    owner_disabled = not win.is_enabled(owner)
                except Exception:
                    owner_disabled = False
            elapsed = now - started
            if owner_disabled and elapsed < modal_timeout:
                if not logged_slow and elapsed >= timeout:
                    logged_slow = True
                    print(f"Owner window {hex(owner)} is disabled with no Save As dialog yet after {elapsed:.1f}s; waiting up to {modal_timeout}s", flush=True)
            elif elapsed >= timeout:
                break
        sleep(.2)
    raise RuntimeError(f"Timeout waiting for {description}")


def log_network_socket_diagnostics():
    """Print Windows TCP socket state counts and dynamic port range for ERR_NO_BUFFER_SPACE debugging."""
    if sys.platform != "win32":
        return
    try:
        netstat = subprocess.run(["netstat", "-ano", "-p", "tcp"], capture_output=True, text=True, timeout=10)
        states = {}
        for line in netstat.stdout.splitlines():
            parts = line.split()
            if len(parts) >= 4 and parts[0].upper() == "TCP":
                states[parts[3].upper()] = states.get(parts[3].upper(), 0) + 1
        dyn = subprocess.run(["netsh", "int", "ipv4", "show", "dynamicport", "tcp"], capture_output=True, text=True, timeout=10)
        print("TCP socket states", json.dumps(states, sort_keys=True), flush=True)
        print("TCP dynamic ports", " | ".join(l.strip() for l in dyn.stdout.splitlines() if l.strip()), flush=True)
    except Exception as err:
        print(f"Socket diagnostics failed: {err}", flush=True)


def check_canvas(call, state, wait_for, pid):
    """Exercise the native tool and its sandbox on the packaged browser."""
    def canvas(**args):
        return json.loads(call("canvas", session="display", **args)["text"])

    original = next(t["tab_id"] for t in state()["tabs"] if t["active"])
    opened = canvas(title="Build monitor", html=Path(__file__).with_name("canvas-example.html").read_text(encoding="utf-8"))
    tab = opened["tab"]
    assert opened["revision"] == 1 and not opened["paused"], opened
    assert next(t["tab_id"] for t in state()["tabs"] if t["active"]) == original
    assert tab in json.loads(call("cleanup", session="display")["text"])["kept_important_or_busy"]
    assert json.loads(call("close_agent_tabs")["text"])["closed"] == 0
    for session, target in [("other", tab), ("display", original)]:
        try:
            call("canvas", session=session, tab=target, html="wrong tab")
        except RuntimeError as err:
            assert "opened by this session" in str(err), err
        else:
            raise AssertionError("Canvas accepted the wrong owner or tab")
    call("activate_tab", tab_id=tab)

    def js(script):
        return call("execute_js", tab_id=tab, script=script)["text"]

    def click(selector):
        call("click", tab=tab, session="display", selector=selector, snapshot=False)

    assert js("document.querySelector('iframe').contentDocument === null") == "true"
    if sys.platform == "win32":
        # Save the first working sandbox before testing changes, selection and restart.
        previews = Path("previews")
        previews.mkdir(exist_ok=True)
        initial = base64.b64decode(call("screenshot", tab_id=tab)["data"])
        assert initial.startswith(b"\x89PNG\r\n\x1a\n"), "Expected the first Canvas screenshot"
        (previews / "canvas-initial.png").write_bytes(initial)
    other = json.loads(call("canvas", session="other", title="Separate task",
                            html="<span id='count'>0</span>")["text"])["tab"]
    assert other != tab
    update = json.loads(call("canvas", session="other", tab=other, patch={"count": "1"})["text"])
    assert update["revision"] == 2 and canvas(tab=tab)["revision"] == 1
    assert next(t["tab_id"] for t in state()["tabs"] if t["active"]) == tab
    call("close_tab", session="other", tab_id=other)
    assert canvas(tab=tab, patch={"count": "48"})["revision"] == 2
    click("#pause")
    queued = canvas(tab=tab, patch={"count": "49"}, title="Windows checks")
    assert queued["pending"] and queued["paused"] and queued["revision"] == 2, queued
    assert json.loads(js("document.title")) == "Build monitor - Tachyon Canvas"
    click("#pause")
    wait_for("the queued update", lambda: json.loads(js("document.title")) == "Windows checks - Tachyon Canvas")
    if sys.platform == "win32":
        (previews / "canvas.png").write_bytes(base64.b64decode(call("screenshot", tab_id=tab)["data"]))

    # A real click inside the sandbox returns the updated value. A script-driven
    # click is ignored, and changing another element preserves the local counter.
    nested = canvas(tab=tab, html="""<style>body{margin:0}</style>
        <div id="host"></div><span id="item">old</span>
        <script>const host=document.getElementById('host').attachShadow({mode:'open'});
        host.innerHTML='<div></div>';
        const editor=host.firstChild.attachShadow({mode:'open'});
        editor.innerHTML='<button data-send="pick" style="display:block;width:200px;height:80px" value="0">Pick</button>'+
          '<canvas></canvas><svg></svg><span data-canvas-state="mode">phone</span>';
        const b=editor.querySelector('button'); b.click();
        b.onclick=()=>b.value=String(Number(b.value)+1)</script>""")
    assert nested["health"]["layout"]["surfaces"] == 2, nested
    assert nested["health"]["controls"][0]["name"] == "pick", nested
    assert nested["health"]["state"]["mode"] == "phone", nested
    y = int(float(js("document.querySelector('iframe').getBoundingClientRect().top"))) + 25
    assert js(f"document.elementFromPoint(50,{y}) === document.querySelector('iframe')") == "true"
    for i in range(2):
        canvas(tab=tab, patch={"item": str(i)})
        call("click", session="display", tab=tab, x=50, y=y, snapshot=False)
        result = canvas(tab=tab, after=i, wait_ms=2500)
        assert result["cursor"] == i + 1 and len(result["events"]) == 1, result
        assert result["events"][0]["value"] == str(i), result
    js("window.previousFrame=document.querySelector('iframe'); true")
    call("reload", tab_id=tab)
    wait_for("Canvas content reload", lambda: js("window.previousFrame !== document.querySelector('iframe')") == "true")
    assert canvas(tab=tab, patch={"item": "still here"})["revision"] == 7
    assert len(canvas(tab=tab)["events"]) == 2 and canvas(tab=tab, after=2)["events"] == []
    if sys.platform == "win32":
        click("#save")
        observed = set()

        def private_download(download):
            assert "owner" not in download and "session" not in download
            for args in [{}, {"tab": tab}]:
                other = json.loads(call("downloads", session="other", **args)["text"])
                assert not any(d["id"] == download["id"] for d in other), "Leaked a download"
            try:
                call("downloads", session="other", wait_for=download["id"], timeout=1000)
                raise AssertionError("Another session waited for the download")
            except RuntimeError as err:
                assert "Download not found" in str(err), err

        save_attempts = {}

        def saved():
            downloads = json.loads(call("downloads", session="display", tab=tab)["text"])
            if downloads:
                latest = downloads[0]
                if latest["state"] not in observed:
                    observed.add(latest["state"])
                    private_download(latest)
                    print("Canvas HTML download", latest["state"], flush=True)
                if latest["state"] == "Completed":
                    return latest
                assert latest["state"] == "InProgress", latest
            confirm_save(pid, attempts=save_attempts)
            return None

        try:
            wait_for("Canvas HTML export", saved, 12)
        except Exception:
            log_save_dialog_diagnostics(pid)
            if observed or save_attempts:
                raise
            print("Retrying Canvas #save click once after missing dialog/download", flush=True)
            click("#save")
            try:
                wait_for("Canvas HTML export retry", saved, 12)
            except Exception:
                log_save_dialog_diagnostics(pid)
                raise
        download = saved()
        exported = Path(download["path"]).read_text(encoding="utf-8")
        assert 'sandbox="allow-scripts"' in exported and "allow-same-origin" not in exported
        assert "still here" in exported and "Content-Security-Policy" in exported
        print("Canvas HTML saved with latest patch and sandbox", flush=True)
    call("navigate", tab_id=tab, url="data:text/html,Other%20page")
    wait_for("regular page after Canvas", lambda: json.loads(js("document.body?.innerText ?? ''")) == "Other page")
    listing = json.loads(call("tabs", session="display")["text"])
    assert not next(t for t in listing["tabs"] if t["tab"] == tab).get("canvas")
    call("activate_tab", tab_id=original)
    call("close_tab", tab_id=tab)
    if sys.platform == "win32":
        private_download(download)
        assert json.loads(call("downloads", tab=tab, wait_for=download["id"])["text"]) == download
        print("Download history stayed private after closing the source tab", flush=True)
    # A pending read must not block drawing,
    # take over the tab or ignore input from a concurrent request.
    marks = [{"points": [[22, 38]], "label": "Sketch"},
             {"points": [[36, 38], [60, 38], [58, 35], [60, 38], [58, 41]]},
             {"points": [[70, 38]], "label": "Try it"}]
    tab = canvas(title="First idea", marks=marks, activate=True)["tab"]
    assert json.loads(js("document.querySelector('#pen').getAttribute('aria-pressed')")) == "true"
    assert js("document.querySelector('#agent').childElementCount") == "3"
    try:
        call("canvas", session="other", tab=tab, after=0)
    except RuntimeError as err:
        assert "opened by this session" in str(err), err
    else:
        raise AssertionError("Another session read private ink")
    top = float(js("document.querySelector('main').getBoundingClientRect().top"))
    width, height = canvas(tab=tab)["viewport"]

    def mouse(kind, x, y):
        call("devtools", session="display", tab=tab, method="Input.dispatchMouseEvent",
             params={"type": kind, "button": "left", "buttons": int(kind != "mouseReleased"),
                     "clickCount": 1, "x": x * width / 100, "y": top + y * height / 100})

    def listen(after):
        events = canvas(tab=tab, after=after, wait_ms=9000)["events"]
        return events, time.perf_counter_ns()

    with ThreadPoolExecutor(max_workers=1) as pool:
        future = pool.submit(listen, 0)
        mouse("mousePressed", 54, 45)
        for x, y in [(55, 33), (59, 29), (72, 29), (75, 35), (74, 44), (66, 48)]:
            mouse("mouseMoved", x, y)
        assert not future.done()
        start = time.perf_counter_ns()
        mouse("mouseReleased", 54, 45)
        events, received = future.result()
        print("Canvas stroke release to listener %.2f ms" % ((received - start) / 1e6), flush=True)
        assert len(events) == 1 and events[0]["name"] == "ink", events
        points = events[0]["points"]
        assert len(points) > 2 and abs(points[0][0] - 54) < 1 and abs(points[-1][1] - 45) < 1, points
    assert js("document.querySelectorAll('#agent circle').length") == "2"
    assert js("document.querySelector('#mine polyline').points.numberOfItems > 2") == "true"
    def save_canvas_preview(filename, selectors):
        if sys.platform == "win32":
            js("for (const selector of " + json.dumps(selectors) + """) {
              const s = document.querySelector(selector).style;
              s.outline = '2px solid #ff615f';
              s.outlineOffset = selector === '#ink' ? '-3px' : '2px';
            }""")
            (previews / filename).write_bytes(base64.b64decode(call("screenshot", tab_id=tab)["data"]))

    save_canvas_preview("canvas-sketch.png", ["#pen", "#undo", "#ink"])
    click("#pause")
    assert canvas(tab=tab, marks=[], patch={"board": "Next idea"})["pending"]
    assert js("document.querySelector('#agent').childElementCount") == "3"
    click("#pause")
    wait_for("the paused sketch", lambda: js("document.querySelector('#agent').childElementCount") == "0")
    assert js("document.querySelector('#mine').childElementCount") == "1"
    click("#undo")
    undo = canvas(tab=tab, after=1)["events"]
    assert len(undo) == 1 and undo[0]["name"] == "undo" and undo[0]["value"] == 1, undo
    assert js("document.querySelector('#mine').childElementCount") == "0"
    call("click", session="display", tab=tab, x=80, y=round(top+40), snapshot=False)
    pin = canvas(tab=tab, after=2)["events"]
    assert len(pin) == 1 and len(pin[0]["points"]) == 1, pin
    assert js("document.querySelectorAll('#mine circle').length") == "1"
    # Measure delivery to the waiting HTTP tool client, excluding model time.
    # Windows monotonic() can round one whole interaction down to zero.
    samples = []
    with ThreadPoolExecutor(max_workers=1) as pool:
        for i in range(12):
            future = pool.submit(listen, 3+i)
            mouse("mousePressed", 18+i*5, 65)
            assert not future.done()
            start = time.perf_counter_ns()
            mouse("mouseReleased", 18+i*5, 65)
            events, received = future.result()
            assert len(events) == 1 and events[0]["id"] == 4+i and len(events[0]["points"]) == 1, events
            samples.append((received - start) / 1e6)
    print(f"Canvas pin release to listener, {len(samples)} samples, "
          f"median {statistics.median(samples):.2f} ms, max {max(samples):.2f} ms", flush=True)
    call("activate_tab", tab_id=original)
    call("close_tab", session="display", tab_id=tab)
    print("Canvas background open, routing, pause, feedback, reload and sketch passed", flush=True)
    # A visual review starts with a real selection before anyone has clicked.
    review = Path(__file__).with_name("canvas-review.html").read_text(encoding="utf-8")
    start = canvas(title="Cover review", html=review, activate=True)
    tab = start["tab"]
    assert start["health"]["ready"] and start["cursor"] == 0, start
    assert start["health"]["layout"]["surfaces"] == 2, start
    assert [c["selected"] for c in start["health"]["controls"]] == [True, False], start
    assert canvas(tab=tab, activate=False)["revision"] == 1
    assert start["patch_budget"] == {"bytes": 524286, "targets": 128}, start
    # A phone-size preview reads the current frame and names the letters
    # outside the margin, without moving or recording anything.
    shot = call("canvas", session="display", tab=tab, all_blocks=True,
                preview={"width": 168, "target": "Coral", "pixel_ratio": 2,
                         "badge": {"width": 34, "height": 18}, "safe_area": [0, 0, 0, 16]})
    preview = json.loads(shot[0]["text"])["preview"]
    image = base64.b64decode(shot[1]["data"])
    assert shot[1]["mimeType"] == "image/png" and int.from_bytes(image[16:20], "big") == 336, preview
    assert preview["image"] == [336, 189] and "drawn_over" not in preview, preview
    outside = {item.get("text"): item.get("chars", "") for item in preview["covered"]["safe_area"]}
    assert "M" in outside.get("MAKE IT", "") and "R" in outside.get("RAIN", ""), preview
    board = call("canvas", session="display", tab=tab, all_blocks=True, preview={"width": 390, "phone": True})
    assert int.from_bytes(base64.b64decode(board[1]["data"])[16:20], "big") == 410
    after = canvas(tab=tab)
    assert after["cursor"] == 0 and after["viewport"] == start["viewport"], after
    assert after["health"]["layout"] == start["health"]["layout"], after
    if sys.platform == "win32":
        (previews / "canvas-phone-preview.png").write_bytes(image)
    assert not canvas(recent=True)["recent"]
    assert js("document.querySelector('iframe').contentDocument === null") == "true"
    box = start["health"]["controls"][1]["bounds"]
    call("click", tab=tab, session="display", x=box["x"]+9, y=box["y"]+9, snapshot=False)
    state_after = canvas(tab=tab, after=0, wait_ms=2500)
    assert state_after["events"][0]["value"] == "Moonlight", state_after
    assert state_after["health"]["controls"][1]["selected"], state_after
    top = float(js("document.querySelector('main').getBoundingClientRect().top"))
    width, height = state_after["viewport"]
    click("#pick")
    # Give the compositor a frame to hand input from the embedded document
    # to the drawing layer before dispatching the very first pointer event.
    assert json.loads(js("document.querySelector('#pick').getAttribute('aria-pressed')")) == "true"
    js("requestAnimationFrame(()=>requestAnimationFrame(()=>window.selectionPainted=true));true")
    wait_for("the selection overlay to paint",lambda: js("window.selectionPainted === true") == "true",4)
    assert json.loads(js(f"document.elementFromPoint({width*.6},{top+height*.25}).id")) == "ink"
    mouse("mousePressed", 60, 25)
    mouse("mouseMoved", 88, 48)
    mouse("mouseReleased", 88, 48)
    picked = canvas(tab=tab, after=1, wait_ms=2500)
    assert picked.get("selection", {}).get("target", {}).get("id") == "Moonlight", picked
    assert picked["selection"]["revision"] == 1 and picked["selection"]["region"]["width"] > 10
    assert js("document.querySelector('#focus rect') !== null") == "true"
    blocks = call("canvas",session="display",tab=tab,crop=True,all_blocks=True)
    assert blocks[1]["type"] == "image" and blocks[1]["mimeType"] == "image/png"
    crop = base64.b64decode(blocks[1]["data"])
    assert 0 < int.from_bytes(crop[16:20], "big") < width
    snapshot = call("snapshot",session="display",tab=tab,all_blocks=True)
    assert json.loads(snapshot[-1]["text"])["canvas"]["controls"][1]["selected"]
    click("#keep")
    wait_for("the review to be saved", lambda: json.loads(js("document.querySelector('#keep span').textContent")) == "Saved", 5)
    item, = canvas(recent=True)["recent"]
    assert item["title"] == "Cover review"
    assert not json.loads(call("canvas",session="other",recent=True)["text"])["recent"]
    save_canvas_preview("canvas-review.png", ["#pick", "#keep", "#status", "#ink"])
    # The old frame must still be usable after a failed replacement.
    js("window.goodFrame=document.querySelector('iframe');true")
    for broken, reason in [("<script>throw Error('Missing cover')</script>", "Missing cover"),
                           ("<div data-canvas-id='x' data-canvas-json='bad'></div>", "Invalid data-canvas-json"),
                           ("<div data-canvas-id='x' data-canvas-json='{}'></div>" * 2, "unique editor IDs"),
                           ("<img src='data:image/png;base64,AA=='>", "image")]:
        try:
            canvas(tab=tab,html=broken)
            raise AssertionError("Broken replacement was committed")
        except RuntimeError as err:
            assert reason in str(err), err
        assert js("window.goodFrame === document.querySelector('iframe')") == "true"
        assert json.loads(js("document.querySelector('#state').textContent")) == "Check"
    assert canvas(tab=tab)["revision"] == 1
    call("close_tab", session="display", tab_id=tab)
    resumed = canvas(restore=item["id"],activate=True)
    tab = resumed["tab"]
    assert tab != item["previous_tab"] and resumed["kept"], resumed
    assert resumed["health"]["controls"][1]["selected"] and resumed["selection"], resumed
    assert canvas(restore=item["id"])["tab"] == tab
    click("#keep")
    wait_for("forget saved review",lambda: not canvas(recent=True)["recent"],5)
    # Choices are listed by their linked label and picked by name or ID. An
    # agent's choice runs the page's handlers and is never the user's feedback.
    branches = canvas(tab=tab, html="<fieldset>" + "".join(
        f'<label data-canvas-id="b{i}"><input type="radio" name="branch" value="{i}"'
        f'{" checked" if i == 1 else ""}> Branch {i}</label>' for i in range(1, 9)) +
        """</fieldset><span data-canvas-state="branch" id="shown">1</span>
        <script>addEventListener('change',e=>{document.getElementById('shown').textContent=e.target.value})</script>""")
    options = branches["health"]["choices"]
    assert [c["label"] for c in options] == [f"Branch {i}" for i in range(1, 9)], branches
    assert options[0]["selected"] and options[2]["id"] == "b3" and options[2]["group"] == "branch", options
    chose = canvas(tab=tab, choose="branch 3")
    assert chose["chosen"]["selected"] and chose["health"]["state"]["branch"] == "3", chose
    assert chose["cursor"] == branches["cursor"] and not chose["events"], chose
    assert canvas(tab=tab, choose="b5")["health"]["choices"][4]["selected"]
    listed = call("snapshot", session="display", tab=tab, all_blocks=True)
    assert "Branch 5" in listed[-1]["text"], listed
    def refused(reason, **args):
        try:
            canvas(tab=tab, **args)
        except RuntimeError as err:
            assert reason in str(err), err
        else:
            raise AssertionError("Canvas accepted " + str(args))

    click("#pause")
    refused("paused", choose="Branch 2")
    click("#pause")
    refused("No radio", choose="Branch 9")
    budget = canvas(tab=tab, patch={"shown": "9"})["patch_budget"]
    assert budget == {"bytes": 524288 - len('{"shown":"9"}'), "targets": 127}, budget
    refused("Patches would total", patch={"shown": "x" * 524288})
    # A late failure must change status even when a page never sends a click.
    late = canvas(tab=tab, html="""<button data-send="draft" aria-pressed="true">A</button>
        <input type="password" data-send="secret" value="not-for-agents">
        <span data-canvas-state="mode">phone</span>
        <script>setTimeout(()=>{throw Error('Late error')},800)</script>""")
    assert late["health"]["controlCount"] == 1 and "not-for-agents" not in str(late)
    assert late["health"]["state"]["mode"] == "phone"
    wait_for("the late exception",lambda: json.loads(js("document.querySelector('#state').textContent")) == "Check",5)
    assert not canvas(tab=tab)["health"]["ready"]
    call("activate_tab",tab_id=original)
    call("close_tab", session="display", tab_id=tab)
    print("Canvas default selections, control bounds, crop, last good frame and recovery passed",flush=True)



def sample_pdf(hostile=False):
    import zlib

    def jpeg(size, count=1):
        # A constant gray block with a one-symbol DC and AC table. The
        # refusal cases change the frame header before any scan is read.
        table = b"\x01" + bytes(16)
        components = b"".join(bytes([i, 0x11, 0]) for i in range(1, count + 1))
        return (b"\xff\xd8\xff\xdb\x00\x43\x00" + b"\x01" * 64
                + b"\xff\xc0\x00" + bytes([8 + len(components), 8]) + size.to_bytes(2, "big") * 2
                + bytes([count]) + components + b"\xff\xc4\x00\x26\x00" + table + b"\x10" + table
                + b"\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x3f\xff\xd9")

    def image(width, height, options, data):
        return (b"<< /Type /XObject /Subtype /Image /Width %d /Height %d %s /Length %d >>\nstream\n"
                % (width, height, options, len(data)) + data + b"\nendstream")

    def stream(options, data):
        return b"<< %s /Length %d >>\nstream\n" % (options, len(data)) + data + b"\nendstream"

    gray = b"/ColorSpace /DeviceGray /BitsPerComponent 8 "
    dct = gray + b"/Filter /DCTDecode"
    streams = [
        b"BT /F1 24 Tf 30 200 Td (First page) Tj ET",
        b"0 1 0 rg 0 0 320 240 re f BT /F1 24 Tf 30 120 Td 0 g (Second page) Tj ET",
        b"q 320 0 0 240 0 0 cm BI /W 1 /H 1 /CS /RGB /BPC 8 ID \xff\x00\x00 EI Q",
    ]
    images = [image(1, 1, dct, jpeg(1))]
    resources = b"/XObject << /Photo 4 0 R >>"
    if hostile:
        # Page 2 declares a 4-gigapixel image but has only one pixel of data.
        # Page 3 has 80,000 repeated characters in a tiny compressed stream.
        streams = [streams[0], b"q 320 0 0 240 0 0 cm /Huge Do Q",
                   b"BT /F1 1 Tf 0 230 Td 1 TL " + (b"(" + b"A" * 400 + b") Tj T* ") * 200 + b"ET",
                   b"BT /F1 1 Tf (" + b"X" * 80000 + b") Tj ET",
                   # Keep the new fixtures out of the viewer's opening pages.
                   # 320 KiB of adjacent strings exceeds both operand caps.
                   *([streams[0]] * 86),
                   b"/Mismatch Do", b"/Soft Do", b"/Masked Do",
                   b"BT /F1 1 Tf [" + (b"(" + b"A" * 512 + b")") * 640 + b"] TJ ET",
                   b"/Coefficients Do", b"/JPX Do", b"/JBIG Do", b"/Fax Do",
                   b"/Bad Do", b"/Predict Do", b"/Lzw Do", b"/Ramp sh", b"/Mesh sh",
                   b"BT /F1 1 Tf (" + b"A" * 8192 + b") Tj ET", streams[0], streams[0]]
        predictor = b" /DecodeParms << /Predictor 12 /Columns 536870913 /Colors 1 /BitsPerComponent 8 >>"
        cmap = (b"begincmap\n1 begincodespacerange\n<00> <FF>\nendcodespacerange\n"
                b"1 beginbfchar\n<41> <" + b"0041" * 64 + b">\nendbfchar\nendcmap")
        resources = (b"/XObject << /Mismatch 5 0 R /Soft 6 0 R /Masked 8 0 R "
                     b"/Coefficients 10 0 R /JPX 11 0 R /JBIG 12 0 R /Fax 13 0 R "
                     b"/Bad 14 0 R /Predict 15 0 R /Lzw 16 0 R >> "
                     b"/Shading << /Ramp << /ShadingType 2 /ColorSpace /DeviceGray "
                     b"/Coords [0 0 320 0] /Function 17 0 R >> /Mesh 18 0 R >>")
        images = [
            image(65536, 65536, gray, b"\xff"),
            image(1, 1, dct, jpeg(30000)),
            image(1, 1, gray + b"/SMask 7 0 R", b"\xff"),
            # Each raster fits, but the mask, unpacked samples and RGBA
            # output together leave no space for the page stream.
            image(4096, 2048, b"/ColorSpace /DeviceGray /BitsPerComponent 16", b"\xff"),
            image(1, 1, gray + b"/Mask 9 0 R", b"\xff"),
            image(1, 1, b"/ImageMask true /BitsPerComponent 1 /Filter /DCTDecode", jpeg(30000)),
            image(2800, 2800, b"/ColorSpace /DeviceCMYK /BitsPerComponent 8 /Filter /DCTDecode", jpeg(2800, 4)),
            *(image(1, 1, gray + b"/Filter /" + codec, b"\x00")
              for codec in (b"JPXDecode", b"JBIG2Decode", b"CCITTFaxDecode")),
            image(1, 1, dct, b"\xff\xd8\xff\xd9"),
            image(1, 1, gray + b"/Filter /FlateDecode" + predictor, zlib.compress(b"\x00\xff")),
            image(1, 1, gray + b"/Filter /LZWDecode" + predictor, b"\x80\x40\x40"),
            stream(b"/FunctionType 0 /Domain [0 1] /Range [0 1] /Size [16777216] /BitsPerSample 8", b"\x00"),
            stream(b"/ShadingType 5 /ColorSpace /DeviceGray /BitsPerCoordinate 8 /BitsPerComponent 8 "
                   b"/VerticesPerRow 16777216 /Decode [0 1 0 1 0 1]", b"\x00\x00\x00"),
            stream(b"", cmap),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode 19 0 R >>",
        ]
    else:
        streams.append(b"q 320 0 0 240 0 0 cm /Photo Do Q")
    kids = b" ".join(b"%d 0 R" % (4 + len(images) + 2 * i) for i in range(len(streams)))
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Count %d /Kids [%s] >>" % (len(streams), kids),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        *images,
    ]
    for page, data in enumerate(streams, 1):
        xobjects = resources
        if hostile and not 91 <= page <= 103:
            xobjects = b"/XObject << /Huge 4 0 R >>" if page == 2 else b""
        data = zlib.compress(data)
        objects.extend([
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 320 240] /Resources "
            b"<< /Font << /F1 %d 0 R >> %s >> /Contents %d 0 R >>"
            % (20 if page == 104 else 3, xobjects, len(objects) + 2),
            b"<< /Filter /FlateDecode /Length %d >>\nstream\n" % len(data) + data + b"\nendstream",
        ])
    pdf = b"%PDF-1.4\n"
    xref = b"xref\n0 %d\n0000000000 65535 f \n" % (len(objects) + 1)
    for index, obj in enumerate(objects, 1):
        xref += b"%010d 00000 n \n" % len(pdf)
        pdf += b"%d 0 obj\n" % index + obj + b"\nendobj\n"
    return pdf + xref + b"trailer << /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (
        len(objects) + 1, len(pdf))


def check_pdf(call, personal, root):
    import zlib

    requests = []
    class Manual(BaseHTTPRequestHandler):
        def do_GET(self):
            if self.path not in ("/manual", "/hostile"):
                return self.send_error(404)
            requests.append(self.path)
            data = sample_pdf(self.path == "/hostile")
            self.send_response(200)
            self.send_header("Content-Type", "application/pdf")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    with serve(Manual) as origin:
        url = f"{origin}/manual"
        status, snapshot = call("open", session="pdf", url=url, all_blocks=True)
        assert json.loads(snapshot["text"])["format"] == "PDF"
        tab = json.loads(status["text"])["tab"]

        refused = partial(assert_refused, call)

        # Other sessions stay isolated. User tabs support inspection and explicit close.
        for name in ("close_tab", "close_page"):
            refused(name, message="opened by this session", session="other", tab_id=tab)
            refused(name, message="force=true", session="pdf", tab_id=personal)
            refused(name, message="sessionKey", tab_id=tab)
        for name in ("read", "capture"):
            refused(name, message="opened by this session", session="other", tab=tab, page=1)
            refused(name, message="Invalid session proof", tab=tab, page=1)
        refused("read", message="opened by this session", session="other", tab=tab)
        checked = json.loads(call("check", session="pdf", tab=personal, all_blocks=True)[0]["text"])
        assert checked["owner_relation"] == "user" and not checked["mine"], checked
        assert json.loads(call("close_agent_tabs", session="pdf-other")["text"])["closed"] == 0

        def read(**args):
            return json.loads(call("read", session="pdf", tab=tab, all_blocks=True, **args)[1]["text"])

        doc = read()
        print("PDF read", doc, flush=True)
        assert doc["format"] == "PDF" and doc["page_count"] == 4
        assert "Page 1" in doc["text"] and "First page" in doc["text"] and "Second page" in doc["text"]
        assert "no text layer" in read(page=3)["text"]
        assert "no text layer" in read(page=3, limit=1)["notice"]
        assert len(read(page=2, find="Second")["matches"]) == 1
        part = read(page=2, end_page=3, limit=9)
        assert len(part["text"]) == part["next"] == 9
        rest = read(page=2, end_page=3, offset=part["next"])["text"]
        assert "Second page" in part["text"] + rest and "First page" not in rest
        image = call("capture", session="pdf", tab=tab, page=2, all_blocks=True)[1]
        assert image["_meta"]["page"] == 2 and image["mimeType"] == "image/png"
        def first_pixel(block):
            png = base64.b64decode(block["data"])
            assert png.startswith(b"\x89PNG") and png[24:26] in (b"\x08\x02", b"\x08\x06")
            # The first pixel of the first row is literal for all PNG filters.
            first = png.index(b"IDAT") + 4
            return zlib.decompressobj().decompress(png[first:], 4)[1:]

        # Only page 2 is green. Reject blank frames and wrong-page captures.
        assert first_pixel(image) == b"\x00\xff\x00"
        # A normal image remains visible with the decoder limits enabled.
        photo = call("capture", session="pdf", tab=tab, page=3, all_blocks=True)[1]
        assert first_pixel(photo) == b"\xff\x00\x00"
        jpeg = call("capture", session="pdf", tab=tab, page=4, all_blocks=True)[1]
        assert first_pixel(jpeg) == b"\x80\x80\x80"
        assert requests == ["/manual"], requests
        call("close_page", session="pdf", tab_id=tab)
        print("Background PDF ownership, text, pagination, missing text and capture passed", flush=True)

        marker = "window.pdfPersonalMarker"
        assert call("execute_js", tab_id=personal, script=f"{marker} = 741")["text"] == "741"

        def responsive():
            start = time.monotonic()
            assert call("execute_js", tab_id=personal, script=marker)["text"] == "741"
            ms = (time.monotonic() - start) * 1000
            assert ms < 1500, ms
            return ms

        status = call("open", session="pdf", url=url.replace("/manual", "/hostile"))
        tab = json.loads(status["text"])["tab"]
        started = time.monotonic()
        refused("capture", message="maximum allowed size", session="pdf", tab=tab, page=2)
        doc = read(page=3, end_page=22, limit=50000)
        assert doc["page_count"] == 106 and doc["truncated_page"] == 3, str(doc)[:400]
        assert doc["truncated"] and len(doc["text"]) == 50000 and "truncated" in doc["notice"]
        assert "Page 4" not in doc["text"] and doc["next"] is None
        refused("read", message="token exceeds", session="pdf", tab=tab, page=4)
        assert read(page=105, end_page=106)["next_page"] is None
        assert requests == ["/manual", "/hostile"], requests
        elapsed = time.monotonic() - started
        assert elapsed < 10, elapsed
        print(f"PDF image refused and long text truncated in {elapsed:.2f}s", flush=True)
        for name, page, reason in [
            ("capture", 91, "JPEG dimensions"),
            ("capture", 92, "decoded stream budget"),
            ("capture", 93, "JPEG dimensions"),
            ("read", 94, "text operand budget"),
            ("capture", 94, "text operand budget"),
            ("capture", 95, "decoded stream budget"),
            ("capture", 96, "Unsupported PDF filter: JPXDecode"),
            ("capture", 97, "Unsupported PDF filter: JBIG2Decode"),
            ("capture", 98, "Unsupported PDF filter: CCITTFaxDecode"),
            ("capture", 99, "image decoding failed"),
            ("capture", 100, "predictor row"),
            ("capture", 101, "predictor row"),
            ("capture", 102, "decoded stream budget"),
            ("capture", 103, "mesh shading"),
            ("read", 104, "expanded text budget"),
        ]:
            started = time.monotonic()
            refused(name, message=reason, session="pdf", tab=tab, page=page)
            elapsed = time.monotonic() - started
            assert elapsed < 3, (page, elapsed)
            assert "First page" in read(page=1)["text"]
            print(f"PDF {name} page {page} refused ({reason}) in {elapsed:.2f}s, "
                  f"personal tab responded in {responsive():.0f} ms", flush=True)
        # Run a non-cooperative loop in the isolated renderer. A JS
        # timeout or a detached debugger cannot pass this process check.
        port = (root / "cdp-port.txt").read_text().strip()
        with subprocess.Popen(["node", Path(__file__).with_name("smoke-pdf.mjs"), port],
                              stdout=subprocess.PIPE, text=True) as watcher:
            assert watcher.stdout.readline().strip() == "armed"
            with ThreadPoolExecutor(max_workers=1) as pool:
                started = time.monotonic()
                request = pool.submit(refused, "read", message="PDF decoding timed out", session="pdf", tab=tab, page=3)
                pid = watcher.stdout.readline().strip()
                assert pid.startswith("decoder PID"), pid
                time.sleep(.5)
                print(f"Blocked {pid}, personal tab responded in {responsive():.0f} ms", flush=True)
                assert not request.done()
                request.result(timeout=11)
                elapsed = time.monotonic() - started
                assert 7.5 <= elapsed <= 11, elapsed
            assert watcher.wait(timeout=4) == 0
            print(watcher.stdout.read().strip(), f"in {elapsed:.2f}s, personal tab still "
                  f"responsive in {responsive():.0f} ms", flush=True)
        assert "Stopped PDF decoder task" in (root / "tachyon.log").read_text(encoding="utf-8")
        assert "First page" in read(page=1)["text"]
        assert requests == ["/manual", "/hostile"], requests
        call("close_tab", session="pdf", tab_id=tab)


def smoke(executable, root, benchmark=False, defaults=False, profile_case=None, mcp_port=0, agent_only=False, proxy=None):
    settings = f"mcp_port = {mcp_port}\ncdp_port = 0\n"
    if not defaults:
        settings += "max_live_tabs = 2\nsuspend_after_secs = 5\ndiscard_grace_mins = 0\n"
    if not benchmark and not profile_case:
        # Exercise sound in the first script, before any agent can interact.
        settings += f'extra_browser_args = "--autoplay-policy=no-user-gesture-required --proxy-server={proxy}"\n'
    settings += 'log_level = "trace"\n' if benchmark or proxy else 'log_level = "info"\n'
    (root / "config.toml").write_text(settings, encoding="utf-8")
    if not benchmark:
        (root / "user.css").write_text("h1 { color: rgb(17, 34, 51) !important; }", encoding="utf-8")
    pages = []
    site = root / "site" if profile_case else root
    for i in range(8 if defaults else 3):
        page = site / f"test{i}.html"
        page.write_text(f"<title>Page {i}</title><h1>Tachyon page {i}</h1><input>", encoding="utf-8")
        pages.append(page.as_uri())
    if profile_case:
        origin, restored = profile_case
        pages = [f"{origin}/test{i}.html" for i in range(len(pages))]
    tabs = [{"title": "", "url": url} for url in ["", *pages]]
    resume = profile_case and restored
    session_file = root / "session.json"
    startup = {"tabs": tabs, "active": 0}
    last_count = None
    two_windows = sys.platform == "darwin" and resume
    if two_windows:
        # A second native new-tab window keeps startup free of renderers.
        startup["windows"] = [{"tabs": [tabs[0]], "active": 0}]
    if resume and sys.platform == "win32":
        prior_session = json.loads(session_file.read_text(encoding="utf-8"))
        startup["canvases"] = prior_session["canvases"]
        assert len(startup["canvases"]) == 1 and "Restart review" not in str(prior_session)
    if resume:
        # An agent's tab as the outgoing browser saves it, with the IDs its run handed out.
        session = hashlib.sha256(b"first").hexdigest()[:24]
        startup["tabs"] = [*tabs, {"url": pages[0], "title": "Example", "agent": {
            "id": 44, "owner": {"session": session, "name": "Smoke", "label": "Research"}, "muted": True}}]
        startup["groups"] = {session: {"label": "Research"}}
        startup["ids"] = [40, 45]
    session_file.write_text(json.dumps(startup), encoding="utf-8")
    # The mark of a run Tachyon restarted after a display error: this start reports it.
    planted = not benchmark and not profile_case
    if planted:
        (root / "running.json").write_text(json.dumps(
            {"pid": 4242, "started": 1, "version": "0.0.1", "reason": "display_error"}), encoding="utf-8")
    launch_started = time.monotonic()
    process = subprocess.Popen([executable, *(["--resume-agent-tabs"] if resume else [])],
                               cwd=executable.parent, env={**os.environ, "TACHYON_DATA": str(root)})

    def diagnostics():
        print("Last tab state", state(), flush=True)
        if (root / "cdp-port.txt").exists():
            port = int((root / "cdp-port.txt").read_text())
            try:
                with urlopen(f"http://127.0.0.1:{port}/json/list", timeout=3) as r:
                    print("CDP targets", [(item["type"], item["title"], item["url"]) for item in json.load(r)])
            except OSError:
                print("CDP did not respond")

    wait_for = partial(wait_for_process, process)
    credentials = partial(credentials_for, root)

    def call(name, *, session=None, meta=None, all_blocks=False, **args):
        if session is not None:
            meta = credentials(session)
        blocks = http_call(endpoint, name, args, meta)
        return blocks if all_blocks else blocks[0]

    refused = partial(assert_refused, call)

    def background_frames(tab, session):
        # A native evaluate also requests frames. Sample through the legacy API instead.
        return int(call("execute_js", session=session, tab_id=tab, script="window.draws")["text"])

    def suspended(tab):
        return next(t for t in state()["tabs"] if t["tab_id"] == tab)["suspended"]

    animation = """
        window.draws = 0;
        function draw() {
            document.body.style.backgroundColor = 'hsl(' + (++window.draws % 360) + ' 60% 40%)';
            window.frame = requestAnimationFrame(draw);
        }
        window.frame = requestAnimationFrame(draw);
    """

    def check_legacy_agent():
        def api(action, **args):
            url = endpoint.rstrip("/").replace("/mcp/", "/api/") + "/" + action
            with urlopen(Request(url, data=json.dumps(args).encode(),
                                 headers={"Content-Type": "application/json"}), timeout=12) as response:
                return json.load(response)

        # A caller cannot create a shared agent tab or claim a group by name.
        original = next(t["tab_id"] for t in state()["tabs"] if t["active"])
        unsigned = {"tachyon/session": credentials("legacy")["tachyon/session"]}
        outdated = ("This Tachyon MCP bridge is outdated. Ask the user to restart this session's "
                    "browser MCP server (or start a new session), then call tabs to recover your pages. "
                    "Restarting Tachyon alone does not update the bridge.")
        # A protocol error, so bridges from before signed sessions forward it
        # without adding their "connected" status or reconnect notice.
        for name in ["tabs", "list_tabs", "cleanup"]:
            refused(name, message=f"{name} protocol error: {outdated}", meta=unsigned)
        for name in ["new_tab", "close_agent_tabs"]:
            refused(name, message="sessionKey")
        for action in ["open", "close-agent"]:
            assert "sessionKey" in api(action, group="same")["error"]
            assert api(action, group="same", _meta=unsigned)["error"] == outdated
        print("Unsigned bridge refused with instructions to restart the session's MCP server", flush=True)
        owner = {"tachyon/sessionKey": base64.b64encode(os.urandom(32)).decode()}
        signed = credentials("legacy")
        opened = json.loads(call("new_tab", meta=owner, url=pages[0], activate=False)["text"])
        tab = opened["tab_id"]
        wait_for("background agent page", lambda: any(
            t["agent"] and t["loaded"] and t["tab_id"] == tab and t["title"] == "Page 0"
            for t in state(meta=owner)["tabs"]))
        assert next(t for t in state()["tabs"] if t["active"])["tab_id"] == original
        denial = "Use a tab opened by this session"
        for meta in [None, signed]:
            listing = state(meta=meta)["tabs"]
            limited = next(t for t in listing if t["tab_id"] == tab)
            assert set(limited) == {"tab_id", "agent", "owner", "active", "loading", "loaded",
                                    "working", "suspended"}, limited
            personal = next(t for t in listing if t["tab_id"] == original)
            assert personal["title"] == "Page 1" and personal["url"] == pages[1], personal
            refused("execute_js", message=denial, meta=meta, tab_id=tab, script="1")
            # Closing needs a verified owner. Unsigned callers get the key instructions.
            refused("close_tab", message=denial if meta else "sessionKey", meta=meta, tab_id=tab)
        refused("read", message=denial, meta=signed, tab=tab)
        assert json.loads(call("execute_js", meta=owner, tab_id=tab, script="document.title")["text"]) == "Page 0"
        assert json.loads(call("close_agent_tabs", meta=signed)["text"])["closed"] == 0
        call("review_tab", meta=owner, tab=tab, keep=True, label="Private review")
        assert json.loads(call("close_agent_tabs", meta=owner)["text"])["closed"] == 0
        call("review_tab", meta=owner, tab=tab, keep=False)
        assert json.loads(call("close_agent_tabs", meta=owner)["text"])["closed"] == 1

        tab = api("open", _meta=signed, group="same", label="First", url=pages[0], activate=True)["tab_id"]
        other = api("open", _meta=owner, group="same", label="Second", url=pages[1])["tab_id"]
        assert next(t for t in state(meta=signed)["tabs"] if t["tab_id"] == tab)["group"] == "First"
        if sys.platform == "win32":
            # Confirm a real pending prompt is visible to the owner while both
            # listing formats withhold the page and its dialog from others.
            def row(meta):
                listing = json.loads(call("tabs", meta=meta, details=True)["text"])
                return next(t for t in listing["tabs"] if t["tab"] == tab)
            wait_for("active prompt page", lambda: row(signed)["title"] == "Page 0")
            call("execute_js", meta=signed, tab_id=tab,
                 script="setTimeout(() => prompt('Private confirmation'), 100); true")
            dialog = wait_for("JavaScript prompt", lambda: row(signed)["dialog"], 8)
            assert dialog["message"] == "Private confirmation", dialog
            assert set(row(owner)) == OTHER_SESSION_FIELDS
            assert row(owner)["limited"] == "other_session"
            assert "title" not in next(t for t in state(meta=owner)["tabs"] if t["tab_id"] == tab)
            call("dialog", meta=signed, tab=tab, accept=False)
            print("Only the owner saw the JavaScript prompt and page details", flush=True)
        for meta in [None, owner]:
            refused("execute_js", message=denial, meta=meta, script="1")  # defaults to active
            refused("close_tab", message=denial if meta else "sessionKey", meta=meta, tab_id=tab)
        refused("read", message=denial, meta=owner, tab=tab)
        assert api("close-agent", _meta=owner, group="same")["closed"] == 1
        assert [t["tab_id"] for t in state()["tabs"]] == [*ids, tab] and other != tab
        call("activate_tab", tab_id=original)
        assert api("close-agent", _meta=signed, group="same")["closed"] == 1
        assert [t["tab_id"] for t in state()["tabs"]] == ids
        print("Legacy MCP and HTTP tabs require an owner and isolate same-name groups", flush=True)

    def check_native_agent():
        # Use the same stdio launcher as the desktop agents, including reconnects.
        def request(thread, name, *, refuse=False, **args):
            replies = native_exchange(root, thread, name, args, timeout=35)
            names = [t["name"] for t in replies[2]["tools"]]
            expected = json.loads(Path(__file__).with_name("catalog-names.json").read_text(encoding="utf-8"))
            assert set(expected["listed"]) <= set(names), names
            assert not set(expected["hidden"]).intersection(names), names
            assert len(names) == len(set(names))
            assert bool(replies[3].get("isError")) == refuse, str(replies[3])[:1000]
            return replies[3]["content"]

        def first(session, name, **args):
            return json.loads(request(session, name, **args)[0]["text"])

        connected = first("first", "connection_status")
        assert connected["state"] == "connected" and "isolation" not in connected, connected
        # The packaged build names the commit GitHub built it from. With no download in this
        # run, asking for a restart shows nothing and leaves the browser running.
        status = first("first", "browser_status")
        assert status["commit"] == os.environ.get("GITHUB_SHA"), status
        assert status["version"] and status["started_seconds_ago"] >= 0, status
        if "TACHYON_VERSION" in os.environ:
            assert status["version"] == os.environ["TACHYON_VERSION"], status
        assert status["update"]["downloaded"] is None and not status["update"]["checks_at_start"], status
        if planted:
            assert status["last_run"]["ended"] == "display_error", status
            assert status["last_run"]["pid"] == 4242, status
            log_text = (root / "tachyon.log").read_text(encoding="utf-8", errors="replace")
            assert "the last run did not close: Tachyon 0.0.1 restarted itself" in log_text
            print("The last run's display error restart was reported", flush=True)
        if sys.platform != "darwin":
            assert "game_running" not in status["restart"]["blocked_by"], status
        asked = first("first", "browser_status", request_restart=True)
        assert "prompt" not in status and asked["prompt"] == "no_update", asked
        assert process.poll() is None
        if sys.platform == "win32":
            check_approval(call, process.pid, wait_for)

        check_pdf(call, ids[2], root)
        a = request("first", "open", url=pages[0], label="Test A")
        info = json.loads(a[0]["text"])
        assert info["muted"] and info["mine"] and "Tachyon page 0" in a[1]["text"], a
        tab = info["tab"]
        keys = json.loads(call("execute_js", session="first", tab_id=tab,
                               script="JSON.stringify([...window[Symbol.for('tachyon.page.v1')].snapshots.keys()])")["text"])
        assert json.loads(keys) and info["session"] not in keys
        if sys.platform == "win32":
            # Install a recurring animation while idle, then make a real command
            # wait on frames. Its completion must stop drawing again.
            call("execute_js", session="first", tab_id=tab, script=animation)
            for attempt in range(2):
                print("Agent before wake", attempt + 1, call("execute_js", session="first", tab_id=tab,
                      script="({state: document.visibilityState, frames: window.draws})")["text"], flush=True)
                wait_for("idle agent hidden", lambda: call(
                    "execute_js", session="first", tab_id=tab, script="document.hidden")["text"] == "true", 6)
                paused = background_frames(tab, "first")
                time.sleep(.5)
                assert background_frames(tab, "first") == paused, "Idle agent kept drawing"
                result = request("first", "evaluate", tab=tab, script="""
                    new Promise(resolve => requestAnimationFrame(() =>
                        requestAnimationFrame(() => resolve(window.draws))))
                """)
                assert int(result[1]["text"]) > paused, result
                assert next(t for t in state()["tabs"] if t["active"])["tab_id"] == ids[2]
            call("execute_js", session="first", tab_id=tab, script="cancelAnimationFrame(window.frame)")
            print("Idle agent drew zero frames and resumed twice without tab activation", flush=True)

            # Check Chromium's real lifecycle, not only Tachyon's suspended flag.
            # Reads must leave the page asleep until a frame-dependent command.
            call("execute_js", session="first", tab_id=tab, script="""
                window.pauses = window.resumes = window.shows = 0;
                document.addEventListener('freeze', () => ++window.pauses);
                document.addEventListener('resume', () => ++window.resumes);
                document.addEventListener('visibilitychange', () => {
                    if (!document.hidden) ++window.shows;
                });
                document.querySelector('input').value = 'still here';
            """)
            wait_for("idle agent suspension", lambda: suspended(tab), 70)
            plain = next(t for t in first("first", "tabs")["tabs"] if t["tab"] == tab)
            assert plain["suspended"] and "renderer_pid" not in plain and "last_resume" not in plain
            def detail():
                return next(t for t in first("first", "tabs", details=True)["tabs"] if t["tab"] == tab)
            frozen = detail()
            assert frozen["suspended"] and (frozen.get("renderer_pid") or frozen.get("shared_with_hidden")), frozen
            assert "Tachyon page 0" in request("first", "read", tab=tab)[1]["text"]
            assert suspended(tab)
            view = json.loads(request("first", "snapshot", tab=tab)[1]["text"])["view"]
            assert "Tachyon page 0" in view and "text" in view, view
            assert suspended(tab)
            assert detail()["last_resume"] == frozen["last_resume"]
            start_ms = int(time.time() * 1000)
            wake = request("first", "evaluate", tab=tab, script="""
                new Promise(resolve => requestAnimationFrame(() => resolve([
                    window.pauses, window.resumes, window.shows, document.querySelector('input').value
                ])))
            """)
            assert json.loads(wake[1]["text"]) == [1, 1, 1, "still here"], wake
            assert not suspended(tab)
            last = detail()["last_resume"]
            assert last["cause"] == "agent" and start_ms <= last["unix_ms"] <= time.time() * 1000, last
            assert next(t for t in state()["tabs"] if t["active"])["tab_id"] == ids[2]
            print("Read and snapshot stayed frozen, evaluate resumed once with state intact", flush=True)

        def output_muted():
            return next(t for t in first("first", "tabs")["tabs"] if t["tab"] == tab)["speaker_muted"]
        assert output_muted() is True
        request("first", "mute", tab=tab, muted=False)
        assert output_muted() is False
        request("first", "mute", tab=tab, muted=True)
        assert output_muted() is True

        def verify_document(title, *, target=None, opener=None, muted=True):
            # Only inspect the tab list. A page command would repair the very
            # mismatch we want to detect, even on a broken build.
            def loaded():
                for row in first("first", "tabs")["tabs"]:
                    if not row["mine"]:
                        continue
                    if target is not None and row["tab"] != target:
                        continue
                    if opener is not None and row["opener"] != opener:
                        continue
                    if row["title"] == title and not row["loading"]:
                        assert row["muted"] is muted, row
                        assert row["speaker_muted"] is muted, row
                        return row["tab"]
                return None

            return wait_for(f"autonomous navigation to {title}", loaded, 10)

        # No waiting, snapshot, read or evaluate on the new page. Check an
        # intentional unmute also survives a script-initiated page change.
        instant = first("first", "open", url=pages[1], wait=False, label="Test A")["tab"]
        verify_document("Page 1", target=instant)
        for muted, page in [(False, 2), (True, 1)]:
            request("first", "mute", tab=instant, muted=muted)
            request("first", "evaluate", tab=instant, script=
                    f"setTimeout(() => location.href = {json.dumps(pages[page])}, 50); true")
            verify_document(f"Page {page}", target=instant, muted=muted)
        request("first", "close_tab", tab=instant)

        def popup(url, title):
            request("first", "evaluate", tab=tab, script=f"""(() => {{
                const a = document.createElement('a');
                a.id = 'popup'; a.href = {json.dumps(url)}; a.target = '_blank';
                a.textContent = 'Open'; document.body.append(a); return true;
            }})()""")
            request("first", "click", tab=tab, selector="#popup", snapshot=False)
            child = verify_document(title, opener=tab)
            request("first", "close_tab", tab=child)
            request("first", "evaluate", tab=tab, script="document.querySelector('#popup').remove(); true")

        popup(pages[2], "Page 2")
        print("Speaker state survived background open, autonomous navigation and popup", flush=True)
        second = first("second", "new_page", url=pages[0], label="Test B")["tab"]
        assert second != tab
        # Reopening A1, B1, A2, A3 should leave A1, A2, A3, B1. Reconnecting
        # to a session must not prepend the new tab or move the whole group.
        third = first("first", "open", url=pages[0], label="Test A")["tab"]
        fourth = first("first", "new_page", url=pages[0], label="Test A")["tab"]
        assert [row["tab"] for row in first("first", "tabs")["tabs"]] == [*ids, tab, third, fourth, second]
        request("first", "close_tab", tab=third)
        request("first", "close_page", tab=fourth)
        assert [row["tab_id"] for row in state()["tabs"]] == [*ids, tab, second]
        # Check both sides by ID, including after each launcher has restarted.
        for session, mine, other in [("first", tab, second), ("second", second, tab)]:
            listing = first(session, "tabs")
            by_id = {row["tab"]: row for row in listing["tabs"]}
            assert by_id[mine]["mine"] and not by_id[other]["mine"], listing
            assert by_id[mine]["session"] == listing["session"], listing
            assert by_id[mine]["title"] == "Page 0" and by_id[mine]["url"] == pages[0]
            assert set(by_id[other]) == OTHER_SESSION_FIELDS
            assert by_id[other]["owner"] == "Smoke"
            assert by_id[ids[2]]["title"] == "Page 1" and by_id[ids[2]]["url"] == pages[1]
            assert listing["connection"]["state"] == "connected" and "isolation" not in listing["connection"]
            assert listing["session"] == credentials(session)["tachyon/session"]
            assert "sessionProof" not in json.dumps(listing)
        # Every request starts a new bridge. Even knowing the other client's
        # exact ID does not let a caller reclaim its tab through either transport.
        stolen = info["session"]
        for name, args in [("read", {"tab": tab}), ("close_tab", {"tab": tab}), ("close_all_pages", {})]:
            error = request("second", name, refuse=True, session=stolen, **args)
            assert "Cannot change session" in error[0]["text"], error
        for meta, reason in [({"tachyon/session": stolen}, "This Tachyon MCP bridge is outdated"),
                             ({**credentials("second"), "tachyon/session": stolen}, "Invalid session proof")]:
            refused("cleanup", message=reason, meta=meta)
        for name, args, reason in [("close_tab", {"tab_id": tab}, "sessionKey"),
                                   ("close_page", {"tab_id": tab}, "sessionKey"),
                                   ("execute_js", {"tab_id": tab, "script": "1"}, "opened by this session")]:
            refused(name, message=reason, **args)
        assert json.loads(call("close_agent_tabs", session="third")["text"])["closed"] == 0
        assert first("first", "tabs", mine=True)["tabs"][0]["tab"] == tab
        check_targets_and_rechecks(request, first, info, tab, second)
        brief = request("first", "read", tab=tab)
        full = request("first", "read", tab=tab, verbose=True)
        assert json.loads(brief[0]["text"]) == {"tab": tab, "mine": True, "owner_relation": "mine"}, brief
        assert brief[1] == full[1] and json.loads(full[0]["text"])["title"] == "Page 0"
        print("Read metadata bytes, compact and full", len(brief[0]["text"].encode()),
              len(full[0]["text"].encode()), flush=True)
        request("first", "diagnostics", tab=tab, enabled=True)
        request("first", "evaluate", tab=tab, script="console.log('example-log');true")
        entries = json.loads(request("first", "diagnostics", tab=tab, enabled=False)[1]["text"])
        assert "example-log" in json.dumps(entries)
        # FedCM's account picker crashes Alloy's browser process, so pages must not see it.
        fedcm = request("first", "evaluate", tab=tab,
                        script="isSecureContext + ',' + ('IdentityCredential' in window)")
        assert fedcm[1]["text"] == "true,false", fedcm
        steps = [{"action": "fill", "selector": "input", "text": "first only"},
                 {"action": "wait", "text": "Tachyon page 0"},
                 {"action": "evaluate", "script": "document.querySelector('input').value"}]
        r = request("first", "perform", tab=tab, actions=steps, snapshot=False)
        assert json.loads(r[-1]["text"])["result"] == "first only", r
        for name, args in [("evaluate", {"script":"document.querySelector('input').value"}),
                           ("fill", {"selector":"input", "text":"changed"}), ("capture", {}), ("close_tab", {})]:
            error = request("second", name, tab=tab, refuse=True, **args)
            assert "opened by this session" in error[0]["text"], error
        assert request("first", "evaluate", tab=tab, script="document.querySelector('input').value")[1]["text"] == "first only"
        assert request("second", "evaluate", tab=second, script="document.querySelector('input').value")[1]["text"] == ""
        # Exercise media calls on the isolated Windows runner without playing to a speaker.
        if sys.platform == "win32" or os.getenv("PULSE_SINK") == "tachyon_trial":
            # Sample real output from before playback, including its first quantum.
            if sys.platform == "win32":
                from speaker_meter import SpeakerMeter
                meter = SpeakerMeter()
            else:
                from virtual_speaker import VirtualSpeaker
                meter = VirtualSpeaker(request, second)
            meter.start()
            # The monitor is running before the view even exists. Require the
            # oscillator to finish, so blocked autoplay can't pass as silence.
            autoplay = root / "autoplay.html"
            autoplay.write_text("""<title>Starting</title><script>
                const ctx = new AudioContext(), tone = ctx.createOscillator();
                tone.connect(ctx.destination);
                tone.onended = () => { document.title = 'Played'; ctx.close(); };
                tone.start(); tone.stop(ctx.currentTime + 0.6); ctx.resume();
            </script>""", encoding="utf-8")
            popup(autoplay.as_uri(), "Played")
            instant = first("first", "open", url=autoplay.as_uri(), label="Test A", wait=False)["tab"]
            verify_document("Played", target=instant)
            request("first", "close_tab", tab=instant)
            request("first", "evaluate", tab=tab, script="""(async () => {
                const ctx = window.tone = new AudioContext();
                const osc = ctx.createOscillator(), sink = ctx.createMediaStreamDestination();
                osc.connect(sink); osc.start(); await ctx.resume();
                const el = document.createElement('audio');
                document.body.append(el); el.srcObject=sink.stream; await el.play(); return true;
            })()""")
            # Cropping to a non-player must leave the tab's soundtrack intact.
            cropped = request("first", "watch", tab=tab, seconds=1, frames=1, selector="input")
            assert any(b["type"] == "image" for b in cropped)
            assert any(b["type"] == "audio" and any(base64.b64decode(b["data"])[44:]) for b in cropped)
            clip = request("first", "listen", tab=tab, seconds=2, selector="audio")
            sound = base64.b64decode(clip[-1]["data"])
            assert sound[:4] == b"RIFF" and len(sound) > 16000 and any(sound[44:]), len(sound)
            watch = request("first", "watch", tab=tab, seconds=2, frames=2, audio=True)
            metadata = [b["text"] for b in watch if b["type"] == "text" and "duration_ms" in b["text"]]
            print("Watch audio source", metadata, flush=True)
            assert any(b["type"] == "audio" and any(base64.b64decode(b["data"])[44:]) for b in watch), metadata
            times = []
            for index, block in enumerate(watch):
                if block["type"] == "image":
                    assert index and watch[index - 1]["type"] == "text"
                    times.append(json.loads(watch[index - 1]["text"])["frame_ms"])
            assert len(times) == 2 and 0 <= times[0] < 1000 <= times[1] < 2000, times
            assert abs(times[1] - times[0] - 1000) <= 500, times
            jpeg_pixels(watch, partial(request, "first"), tab)
            live = request("first", "evaluate", tab=tab, script="document.querySelector('audio').srcObject.getAudioTracks()[0].readyState")
            assert live[1]["text"] == "live", live
            assert output_muted() is True
            meter.finish()
            print("Confirmed Chromium speaker mute, live WAV capture and timed background frames", flush=True)
        plan = first("first", "cleanup", preview=True)
        assert plan["would_close"] == [tab] and plan["closed"] == [], plan
        cleanup = first("first", "close_all_pages")
        assert cleanup["closed"] == [tab], cleanup
        assert first("second", "cleanup")["closed"] == [second]
        check_charts(root, request)
        check_proprietary_codecs(root, request)
        assert next(t for t in state()["tabs"] if t["active"])["tab_id"] == ids[2]
        print("Native MCP: duplicate URLs, session isolation, reconnect and cleanup passed", flush=True)
        check_drag(root, ids[2], partial(call, "activate_tab", tab_id=ids[2]))
        check_page_captures(root)
        check_fill_and_visitor(root)
        if sys.platform == "win32":
            check_video(root, lambda script: call("execute_js", tab_id=ids[2], script=script)["text"])

    def check_targets_and_rechecks(request, first, opened, tab, second):
        # Target IDs go only to the owning session and name the exact Chromium
        # page, even when another session has the same URL open.
        own = {row["tab"]: row for row in first("first", "tabs")["tabs"]}
        other = {row["tab"]: row for row in first("second", "tabs")["tabs"]}
        target = own[tab]["cdp_target"]
        assert target == opened["cdp_target"] and "cdp_target" not in own[second], own
        assert other[second]["cdp_target"] not in (None, target) and "cdp_target" not in other[tab], other
        port = int((root / "cdp-port.txt").read_text())

        def titled(title):
            with urlopen(f"http://127.0.0.1:{port}/json/list", timeout=3) as response:
                return any(t["id"] == target and t["title"] == title for t in json.load(response))
        request("first", "evaluate", tab=tab, script="document.title = 'Target A'; true")
        wait_for("title on the CDP target", lambda: titled("Target A"), 5)
        request("first", "evaluate", tab=tab, script="document.title = 'Page 0'; true")

        site = root / "check"
        site.mkdir()
        (site / "check.html").write_text("""<title>Check</title><script>location.hash = 'saved';
            setTimeout(() => document.body.insertAdjacentHTML('beforeend', '<p id=late>Ready</p>'), 300);
            </script><label><input id=agree type=checkbox checked> Agree</label><p id=price>12 EUR</p>""",
            encoding="utf-8")

        def tab_list():
            return [(t["tab_id"], t["active"]) for t in state()["tabs"]]
        with serve(partial(SimpleHTTPRequestHandler, directory=site)) as origin:
            before = tab_list()
            found = request("first", "check", url=origin + "/check.html", selector="#agree")
            meta, page = json.loads(found[0]["text"]), json.loads(found[1]["text"])
            assert meta["closed"] is True and "cdp_target" not in meta, meta
            assert page["url"] == origin + "/check.html#saved" and page["hash"] == "#saved", page
            assert page["status"] == 200 and page["title"] == "Check", page
            element = page["element"]
            assert element["exists"] and element["visible"] and element["checked"] is True, element
            assert tab_list() == before, "check left a tab behind or moved focus"
            missing = json.loads(request("first", "check", url=origin + "/missing.html")[1]["text"])
            assert missing["status"] == 404 and "element" not in missing, missing
            late = request("first", "check", url=origin + "/check.html", selector="#late",
                           ready={"selector": "#late"}, keep=True)
            meta, page = json.loads(late[0]["text"]), json.loads(late[1]["text"])
            assert page["element"]["text"] == "Ready" and meta.get("closed") is None, late
            assert meta["cdp_target"] not in (None, target), meta
            request("first", "close_tab", tab=meta["tab"])
            assert tab_list() == before
        print("CDP targets matched by owner and one-call checks read status, hash and element state", flush=True)

    def check_cdp():
        path = root / "cdp-port.txt"
        if not path.is_file():
            return False
        port = int(path.read_text())
        try:
            with urlopen(f"http://127.0.0.1:{port}/json/list", timeout=3) as response:
                return any(t["type"] == "page" and t["title"] == "Page 0" for t in json.load(response))
        except OSError:
            return False

    def state(**auth):
        return json.loads(call("list_tabs", **auth)["text"])

    def sample(label, inspect_tab=None):
        if benchmark:
            # Keep complete two-second intervals only. Skip the first two ticks
            # so startup, navigation and renderer teardown don't count as idle.
            measurements = partial(resource_samples, root)
            before = len(measurements())
            inspections = 0
            start = time.monotonic()
            def sampled():
                nonlocal inspections
                if inspect_tab is not None and time.monotonic() - start >= inspections:
                    tool = ("read", "snapshot")[inspections % 2]
                    result = call(tool, session="bench", tab=inspect_tab, all_blocks=True)
                    assert "Tachyon page 0" in result[1]["text"], result
                    inspections += 1
                return len(measurements()) >= before + 7
            wait_for("resource samples", sampled)
            if inspect_tab is not None:
                assert inspections >= 10, inspections
                print(f"Completed {inspections} alternating reads and snapshots", flush=True)
            readings = measurements()[-5:]
            info = state()
            memory, info["cpu_ms_per_s"] = summarize_samples(readings)
            print(f"{label}: {memory} MiB median, "
                  f"{info['cpu_ms_per_s']:.2f} CPU ms/s mean "
                  f"with {sum(t['loaded'] for t in info['tabs'])} views over 5 samples {readings}", flush=True)
            return info
        time.sleep(2.5)
        info = state()
        print(f"{label}: {info['browser_bytes'] / 1048576:.1f} MiB in {info['processes']} processes, "
              f"{sum(t['loaded'] for t in info['tabs'])} views", flush=True)
        return info

    def benchmark_agent():
        # Same hidden page and process tree before and after suspension. No sound
        # or animation. Unmuting opts out of suspension for the control interval.
        tab = json.loads(call("open", session="bench", url=pages[0], muted=False)["text"])["tab"]
        call("execute_js", session="bench", tab_id=tab, script="""
            window.batches = 0;
            const source = new Blob([`
                const scores = new Float64Array(50000);
                onmessage = () => {
                    for (let i = 0; i < scores.length; i++) scores[i] = Math.random();
                    postMessage(scores.sort()[0]);
                };
            `], {type:'text/javascript'});
            const worker = new Worker(URL.createObjectURL(source));
            worker.onmessage = () => { ++window.batches; worker.postMessage(null); };
            worker.postMessage(null);
        """)
        wait_for("hidden worker", lambda: call("execute_js", session="bench", tab_id=tab,
                 script="document.hidden && window.batches > 1")["text"] == "true", 10)
        live = sample("Reading a hidden page with a continuous sorting worker", tab)["cpu_ms_per_s"]
        assert not suspended(tab)
        call("mute", session="bench", tab=tab, muted=True)
        wait_for("worker page suspension", lambda: suspended(tab), 70)
        idle = sample("Reading the same page while suspended", tab)["cpu_ms_per_s"]
        assert suspended(tab)
        if idle:
            print(f"Whole browser CPU reduction during repeated reads: {live / idle:.1f}x", flush=True)
        start = time.monotonic()
        resumed = call("evaluate", session="bench", tab=tab, all_blocks=True, script="window.batches")
        batches = int(resumed[1]["text"])
        print(f"First command after suspension: {(time.monotonic()-start)*1000:.1f} ms", flush=True)
        wait_for("worker to resume", lambda: int(call("execute_js", session="bench", tab_id=tab,
                 script="window.batches")["text"]) > batches, 6)
        call("close_tab", session="bench", tab_id=tab)

    try:
        path = root / "mcp-url.txt"
        wait_for("the native shell", path.is_file)
        cold_start_ms = round((time.monotonic() - launch_started) * 1000)
        endpoint = path.read_text().strip()
        wait_for = partial(wait_for_process, process, on_timeout=diagnostics)
        info = state() if agent_only else sample("Native new tab")
        weight = {"cold_start_ms": cold_start_ms}
        if not agent_only:
            weight["native_new_tab_mib"] = info["browser_bytes"] / 1048576
            weight["native_new_tab_processes"] = info["processes"]
        if mcp_port:
            bound = urlsplit(endpoint)
            assert bound.hostname == "127.0.0.1" and bound.port and bound.port != mcp_port
            print("Authenticated MCP call succeeded on a replacement port", flush=True)
        if startup.get("canvases"):
            def reopened():
                listing = json.loads(call("tabs", session="automatic")["text"])
                return next((t for t in listing["tabs"] if t["mine"] and t.get("canvas") and
                             t["loaded"] and "Sticky draft" in t["title"]), None)
            saved_tab = wait_for("automatic Canvas recovery", reopened)
            resumed = json.loads(call("canvas",session="automatic", tab=saved_tab["tab"])["text"])
            assert resumed["health"]["ready"] and resumed["kept"], resumed
            began = int(resumed["health"]["state"]["began"])
            assert began > 0, resumed
            count = counted(call, saved_tab["tab"], began + 3, wait_for)
            call("close_tab", session="automatic", tab_id=saved_tab["tab"])
            review, = json.loads(call("canvas", session="automatic", recent=True)["text"])["recent"]
            again = json.loads(call("canvas", session="automatic", restore=review["id"])["text"])
            assert int(again["health"]["state"]["began"]) >= count, (count, again)
            call("close_tab", session="automatic", tab_id=again["tab"])
            print("Kept open review automatically restored at startup, and with its last change after closing",
                  flush=True)
        elif not benchmark:
            assert info["processes"] == 1 and not any(t["loaded"] for t in info["tabs"])
        if resume:
            listing = json.loads(call("tabs", session="first")["text"])
            tab, = [t for t in listing["tabs"] if t["mine"]]
            assert tab["previous_tab"] == 44 and tab["tab"] >= 45
            assert not tab["active"] and tab["muted"] and tab["task"] == "Research"
            # The agent hears once, on its first result, which of its tabs came back as which.
            assert listing["browser_restarted"]["tabs"] == [{"previous_tab": 44, "tab": tab["tab"]}], listing
            again = json.loads(call("tabs", session="first")["text"])
            assert "browser_restarted" not in again, again
            refused("close_tab", message=f"now tab {tab['tab']}", session="first", tab_id=44)
            refused("close_tab", message="from before Tachyon restarted", session="first", tab_id=43)
            assert not json.loads(call("cleanup", session="other")["text"])["closed"]
            status = json.loads(call("snapshot", session="first", tab=tab["tab"])["text"])
            assert status["tab"] == tab["tab"]
            assert json.loads(call("cleanup", session="first")["text"])["closed"] == [tab["tab"]]
            info = state()
            print("Agent page resumed on demand with fresh ID and session ownership", flush=True)
        ids = [t["tab_id"] for t in info["tabs"]]
        if two_windows:
            assert len({t["window"] for t in info["tabs"]}) == 2
            ids = [t["tab_id"] for t in info["tabs"] if t["window"] == info["tabs"][0]["window"]]
        assert len(ids) == len(pages) + 1

        def activate(index):
            print(f"Activating test page {index}", flush=True)
            call("activate_tab", tab_id=ids[index + 1])
            wait_for("page title", lambda: any(
                t["active"] and t["loaded"] and t["title"] == f"Page {index}" for t in state()["tabs"]))
            wait_for("document", lambda: f"Tachyon page {index}" in call("get_page_text", tab_id=ids[index + 1])["text"])

        if profile_case:
            if sys.platform == "win32" and not restored:
                check_renderer_cpu(call, pages, ids, wait_for, activate, process.pid)
            # Opening another personal page earlier would share the CPU fixtures' renderer.
            activate(1)
            check_mv3(call, wait_for, ids[2], restored)
            if sys.platform == "win32":
                def board(**args):
                    return json.loads(call("canvas", session="keep", **args)["text"])
                if not restored:
                    kept = board(title="Restart review", display="primary", html="""
                        <button id="move" style="display:block;width:180px;height:64px">Move</button>
                        <button data-send='choice' aria-pressed='true'>Draft</button>
                        <div id="layout" data-canvas-id="cover" data-canvas-json="{}"></div>
                        <span data-canvas-state="restored" id="proof">no</span>
                        <script>
                        const layout=document.querySelector('#layout');
                        document.querySelector('#move').onclick=()=>{
                          layout.dataset.canvasJson=JSON.stringify({x:48,art:'A'.repeat(800)+'<'+ '/script>'});
                          dispatchEvent(new Event('canvaschange'));
                        };
                        addEventListener('canvasrestore',()=>{
                          const old=JSON.parse(layout.dataset.canvasJson);
                          document.querySelector('#proof').textContent=String(old.x);
                        });
                        </script>""")
                    ident = kept["tab"]
                    assert kept["window"]["separate"] and kept["window"]["display"], kept
                    assert kept["health"]["state"]["restored"] == "no", kept
                    assert kept["health"]["editors"][0]["id"] == "cover", kept
                    call("click",session="keep",tab=ident,selector="#keep",snapshot=False)
                    initial, = wait_for("persist across restart",lambda: board(recent=True)["recent"],5)
                    # This button has no data-send. Only an explicit dirty event saves the new layout.
                    top = float(call("execute_js",session="keep",tab_id=ident,
                                     script="document.querySelector('iframe').getBoundingClientRect().top")["text"])
                    call("click",session="keep",tab=ident,x=55,y=top+26,snapshot=False)
                    def layout_saved():
                        # Moving or resizing the window saves too, maybe from before the click.
                        if board(recent=True)["recent"][0]["saved"] <= initial["saved"]:
                            return False
                        copy = (root / "canvases" / f"{initial['id']}.json").read_text(encoding="utf-8")
                        editor, = json.loads(copy.split("\n", 1)[1])["doc"]["editors"]
                        return json.loads(editor["json"]).get("x") == 48
                    wait_for("editor layout update", layout_saved, 5)
                    changed = board(tab=ident)
                    assert json.loads(changed["health"]["editors"][0]["json"])["x"] == 48, changed
                else:
                    saved, = board(recent=True)["recent"]
                    kept = board(restore=saved["id"])
                    assert kept["tab"] != saved["previous_tab"], kept
                    assert kept["window"]["display"] == saved["window"]["display"], kept
                    assert kept["health"]["controls"][0]["selected"], kept
                    assert kept["health"]["state"]["restored"] == "48", kept
                    assert json.loads(kept["health"]["editors"][0]["json"]) == {"x":48,"art":"A"*800+"</script>"}
                    print("Kept Canvas restored on its display after real restart", flush=True)
                call("close_tab", session="keep", tab_id=kept["tab"])
                if not restored:
                    sticky=json.loads(call("canvas", session="automatic",title="Sticky draft",
                                           html=COUNTING_CANVAS,activate=True)["text"])["tab"]
                    call("click",session="automatic",tab=sticky,selector="#keep",snapshot=False)
                    wait_for("sticky review saved",lambda: json.loads(call("execute_js",session="automatic",tab_id=sticky,
                             script="document.querySelector('#keep span').textContent")["text"])=="Saved",5)
                    last_count = counted(call, sticky, counted(call, sticky, 0, wait_for) + 3, wait_for)
        elif agent_only:
            benchmark_agent()
        elif defaults:
            for index in range(len(pages)):
                activate(index)
                if index in (0, 1, 2, 7):
                    sample(f"{index+1} pages with default settings")
            assert len(state()["tabs"]) == len(ids)

            # Use touched, reachable buffers so a garbage collection alone
            # cannot free the pages. Observe real default freeze/unload timers.
            for index in (5, 6):
                activate(index)
                assert call("execute_js", script="""
                    window.payload = new Uint8Array(64 * 1024 * 1024).fill(37);
                    window.payload.byteLength
                """)["text"] == "67108864"
            activate(7)
            call("execute_js", script="window.activeMarker = 81")
            heavy = sample("Two frozen tabs holding 64 MiB each")
            assert all(heavy["tabs"][i + 1]["suspended"] for i in (5, 6))
            time.sleep(100)
            wait_for("default idle unload", lambda: sum(t["loaded"] for t in state()["tabs"]) == 1, 35)
            after = sample("Same tabs after idle unload")
            assert [tab["tab_id"] for tab in after["tabs"]] == ids
            assert after["tabs"][-1]["active"]
            start = time.monotonic()
            assert call("execute_js", script="window.activeMarker")["text"] == "81"
            print(f"Active page response after idle: {(time.monotonic() - start) * 1000:.1f} ms",
                  flush=True)
            # Same-site tabs can share a renderer, which releases its heap
            # gradually even after the views have closed.
            time.sleep(60)
            sample("One minute after idle unload")
            if sys.platform == "win32":
                # Direct CDP retains the original always-drawing behavior.
                # Compare identical pages under each policy on the same runner.
                for native in (False, True):
                    if native:
                        tab = json.loads(call("open", session="bench", url=pages[0])["text"])["tab"]
                    else:
                        tab = json.loads(call("new_tab", session="bench", url=pages[0], activate=False)["text"])["tab_id"]
                    wait_for("background animation page", lambda: any(
                        t["tab_id"] == tab and t["loaded"] and t["title"] == "Page 0"
                        for t in state(session="bench")["tabs"]))
                    call("execute_js", session="bench", tab_id=tab, script=animation)
                    initial = background_frames(tab, "bench")
                    sample("Idle native agent" if native else "Always-drawing CDP agent")
                    print("Background frames during sample", background_frames(tab, "bench") - initial, flush=True)
                    call("close_tab", session="bench", tab_id=tab)
                benchmark_agent()
            activate(5)
            assert json.loads(call("execute_js", script="typeof window.payload")["text"]) == "undefined"
        else:
            activate(0)
            if not benchmark:
                wait_for("the CDP page target", check_cdp)
                wait_for("the custom stylesheet", lambda: json.loads(call(
                    "execute_js", script="getComputedStyle(document.querySelector('h1')).color"
                )["text"]) == "rgb(17, 34, 51)", timeout=5)
                check_held_animations(call, wait_for)
                call("execute_js", script="window.freezeMarker = 42")
                assert base64.b64decode(call("screenshot")["data"])[:8] == b"\x89PNG\r\n\x1a\n"
            info = sample("One local page")
            weight["one_local_page_mib"] = info["browser_bytes"] / 1048576
            if not benchmark:
                assert info["processes"] > 1
            activate(1)
            if benchmark:
                time.sleep(7)
            else:
                wait_for("freeze", lambda: state()["tabs"][1]["suspended"])
            info = sample("Two pages, one idle")
            weight["two_pages_mib"] = info["browser_bytes"] / 1048576
            if not benchmark:
                print("Per-page CEF footprints", [t["task_bytes"] for t in info["tabs"] if t["loaded"]])
            activate(0)
            if not benchmark:
                assert not state()["tabs"][1]["suspended"]
                assert call("execute_js", script="window.freezeMarker")["text"] == "42"
            activate(2)
            wait_for("discard", lambda: not state()["tabs"][2]["loaded"])
            info = sample("Three pages with two-view limit")
            weight["three_pages_mib"] = info["browser_bytes"] / 1048576
            weight["three_pages_processes"] = info["processes"]
            assert len(info["tabs"]) == 4 and sum(t["loaded"] for t in info["tabs"]) == 2
            if not benchmark and sys.platform == "win32":
                import weight_budget
                enforce = "--no-weight-gate" not in sys.argv and os.environ.get("TACHYON_NO_WEIGHT_GATE") != "1"
                weight_budget.check(weight, enforce=enforce)
            activate(1)
            assert len(state()["tabs"]) == 4
            print("Discarded page restored successfully", flush=True)
            if not benchmark:
                check_legacy_agent()
                print("CDP, CSS, PNG capture, and background agent tab verified", flush=True)
                check_native_agent()
                from smoke_pacing import check_pacing
                check_pacing(endpoint, call, credentials, wait_for, ids[2], root / "tachyon.log")
                check_canvas(partial(call, session="display"), state, wait_for, process.pid)
                activate(1)  # Two protected canvases can evict an idle page at the two-view limit.
                # A script setting input.value is not a trusted edit. Send real input
                # through the renderer and make this tab the oldest of three.
                call("execute_js", script="document.querySelector('input').focus(); document.addEventListener('input', e => window.inputTrusted=e.isTrusted)")
                cdp_input(root, {"type": "page", "title": "Page 1"},
                          [("Input.insertText", {"text": "Draft"})], timeout=30)
                print("Input diagnostics", call("execute_js", script="""({
                    inputActive: document.activeElement.tagName, trusted: window.inputTrusted,
                    entered: document.querySelector('input').value === 'Draft',
                    watching: typeof window.__tachyonWatching, binding: typeof window.__tachyonUnsaved
                })""")["text"])
                assert json.loads(call("execute_js", script="document.querySelector('input').value")["text"]) == "Draft"
                activate(0)
                activate(2)
                assert state()["tabs"][2]["loaded"], "Unsaved form was discarded"
                activate(1)
                assert json.loads(call("execute_js", script="document.querySelector('input').value")["text"]) == "Draft"
                print("Unsent text protected under tab pressure", flush=True)
                if sys.platform in ("win32", "linux"):
                    call("execute_js", script="window.detachMarker = 81")
                    if sys.platform == "win32":
                        close_detached = detach_windows_tab(process.pid, 2, len(ids), wait_for, call)
                    else:
                        original = detach_linux_tab(2, len(ids), wait_for)
                    wait_for("the detached tab", lambda: len({t["window"] for t in state()["tabs"]}) == 2)
                    moved = next(t for t in state()["tabs"] if t["tab_id"] == ids[2])
                    assert moved["active"] and moved["window"] != state()["tabs"][0]["window"]
                    assert call("execute_js", tab_id=ids[2], script="window.detachMarker")["text"] == "81"
                    assert json.loads(call("execute_js", tab_id=ids[2], script="document.querySelector('input').value")["text"]) == "Draft"
                    assert base64.b64decode(call("screenshot", tab_id=ids[2])["data"])[:8] == b"\x89PNG\r\n\x1a\n"
                    print("Detached native page retained its renderer, draft and script state", flush=True)
                    if sys.platform == "linux":
                        rejoin_linux_tab(original, wait_for)
                        wait_for("the tab to rejoin its original window",
                                 lambda: len({t["window"] for t in state()["tabs"]}) == 1, 10)
                        assert len(state()["tabs"]) == len(ids)
                        assert call("execute_js", tab_id=ids[2], script="window.detachMarker")["text"] == "81"
                        assert json.loads(call("execute_js", tab_id=ids[2], script="document.querySelector('input').value")["text"]) == "Draft"
                        print("The live tab rejoined the original window with its draft intact", flush=True)
                        subprocess.run(["xdotool", "key", "ctrl+w"], check=True, timeout=4)
                    else:
                        assert close_detached()
                    wait_for("closing the moved tab", lambda: len(state()["tabs"]) == 3)
                if sys.platform == "win32":
                    check_windows_page_input(process.pid, pages, activate, call, wait_for, state,
                                             root / "tachyon.log")
                    check_agent_downloads(process.pid, pages, call, wait_for, root)
                    check_takeover_download(process.pid, pages, call, wait_for, root, process=process)
        if sys.platform == "win32":
            subprocess.run(["pwsh", "-NoProfile", "-Command",
                            f"if (-not (Get-Process -Id {process.pid}).CloseMainWindow()) {{ exit 1 }}"],
                           check=True)
        elif sys.platform == "linux":
            subprocess.run(["xdotool", "key", "alt+F4"], check=True, timeout=4)
        else:
            subprocess.run(["osascript", "-l", "JavaScript", "-e",
                            "ObjC.import('AppKit'); $.NSRunningApplication."
                            f"runningApplicationWithProcessIdentifier({process.pid}).terminate"],
                           check=True, timeout=5)
        assert process.wait(timeout=15) == 0
        assert not (root / "running.json").exists(), "a run that closed leaves no mark"
        if not (benchmark or profile_case or agent_only):
            # A successful POST alone doesn't prove Chromium skipped its save prompt.
            prefs = json.loads((root / "cef" / "Default" / "Preferences").read_text(encoding="utf-8"))
            assert prefs.get("autofill", {}).get("credit_card_enabled") is False, (
                "Chromium payment autofill is still enabled after shutdown")
        if last_count is not None:
            copy, = [text for path in (root / "canvases").glob("*.json")
                     if "Sticky draft" in (text := path.read_text(encoding="utf-8")).split("\n", 1)[0]]
            editor, = json.loads(copy.split("\n", 1)[1])["doc"]["editors"]
            assert int(editor["json"]) >= last_count, (last_count, editor)
            print("Quitting saved a kept Canvas that was still changing", flush=True)
        if two_windows:
            saved = json.loads(session_file.read_text(encoding="utf-8"))
            assert [t["url"] for t in saved["tabs"]] == ["", *pages], saved
            assert len(saved["windows"]) == 1 and len(saved["windows"][0]["tabs"]) == 1, saved
            print("macOS Quit saved both browser windows", flush=True)
        assert "did not finish closing" not in (root / "tachyon.log").read_text(encoding="utf-8", errors="replace")
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
        cef_log = root / "cef/cef.log"
        if cef_log.exists():
            for line in cef_log.read_text(encoding="utf-8", errors="replace").splitlines()[-12:]:
                if not any(key in line.lower() for key in ["token", "cookie", "mcp/", "password"]):
                    print(line)
        log = root / "tachyon.log"
        if log.exists() and not benchmark:
            lines = log.read_text(encoding="utf-8", errors="replace").splitlines()
            for line in [line for line in lines if "mcp ListTabs" not in line][-70:]:
                if not any(key in line.lower() for key in ["token", "cookie", "mcp/", "password", "config {"]):
                    print(line)


def cpu_open(call, session, stage, **args):
    started = time.monotonic()
    try:
        return call(session, "open", **args)["tab"]
    except Exception as error:
        elapsed = time.monotonic() - started
        # An unanswered open may still have created a tab. Never repeat it.
        # Only record activity flags and IDs, never addresses or credentials.
        try:
            rows = call(session, "tabs", mine=True)["tabs"]
            state = [{k: row[k] for k in ("tab", "loaded", "loading", "working", "action", "suspended")
                      if k in row} for row in rows]
        except Exception as probe:
            state = f"status unavailable ({type(probe).__name__})"
        raise RuntimeError(f"Renderer CPU {stage}, open elapsed {elapsed:.2f}s, "
                           f"session tabs after failure: {state}") from error


def check_renderer_cpu(call, pages, personal, wait_for, activate, pid):

    # Separate private contexts need different renderers despite identical
    # URLs. Two ordinary tabs in one session can report their shared process.
    def agent(session, name, **args):
        result = json.loads(call(name, session=session, **args)["text"])
        assert "renderer_participants" not in result
        assert all("renderer_client" not in row for row in result.get("tabs", []))
        return result

    def details(session="cpu", **args):
        return {r["tab"]: r for r in agent(session, "tabs", details=True, **args)["tabs"]}

    def hidden(row):
        assert row.get("shared_with_hidden") is True, row
        assert not any(k.startswith(("renderer_", "cpu_")) for k in row), row

    def protected(row):
        assert "last_resume" not in row and "shared_with_hidden" not in row, row
        assert not any(k.startswith(("renderer_", "cpu_")) for k in row), row

    idle, first, second, media, batch_media, batch_go = [
        cpu_open(agent, session, stage, url=pages[2], private=private, snapshot=False)
        for stage, session, private in [("idle", "cpu", True), ("first", "cpu", False), ("second", "cpu", False),
                                        ("media", "other", True), ("batch media", "other", True),
                                        ("batch navigation", "other", True)]
    ]

    def sleeping():
        rows = {r["tab"]: r for r in agent("cpu", "tabs")["tabs"]}
        return all(rows[t]["suspended"] for t in (idle, first, second, media, batch_media, batch_go))

    wait_for("sleeping CPU fixtures", sleeping, 70)
    own = details(mine=True)
    assert set(own) == {idle, first, second} and own[idle]["renderer_pid"], own
    assert own[first]["renderer_shared_with_tabs"] == 1, own[first]
    # Bounded work on an agent page. Leave gaps for normal event handling.
    busy = cpu_open(agent, "cpu", "busy", url=pages[2], private=True, activate=True, snapshot=False)
    burn = """
        const until = performance.now() + 5000;
        window.burn = setInterval(() => {
            if (performance.now() > until) return clearInterval(window.burn);
            const end = performance.now() + 35;
            while (performance.now() < end) {}
        }, 50);
    """
    call("execute_js", session="cpu", tab_id=busy, script=burn)
    try:
        sample = agent("cpu", "tabs", cpu_seconds=2)
    finally:
        call("execute_js", session="cpu", tab_id=busy, script="clearInterval(window.burn)")
    assert 2000 <= sample["cpu_sample_ms"] < 8000, sample
    rows = {r["tab"]: r for r in sample["tabs"]}
    def check_personal(rows):
        for tab in personal:
            protected(rows[tab])

    check_personal(rows)
    for tab in (media, batch_media, batch_go):
        assert set(rows[tab]) == OTHER_SESSION_FIELDS, rows[tab]
    fields = ("renderer_pid", "renderer_shared", "renderer_shared_with_tabs", "renderer_cpu_percent", "renderer_note", "cpu_note")
    print("Renderer sample (ms)", sample["cpu_sample_ms"],
          [{k: rows[t].get(k) for k in fields} for t in (busy, idle, first, second)], flush=True)
    pids = {rows[t]["renderer_pid"] for t in (busy, idle, first)}
    assert None not in pids and len(pids) == 3, pids
    assert rows[busy]["renderer_shared_with_tabs"] == rows[idle]["renderer_shared_with_tabs"] == 0
    assert rows[busy]["renderer_cpu_percent"] > rows[idle]["renderer_cpu_percent"] >= 0
    assert rows[first]["renderer_pid"] == rows[second]["renderer_pid"]
    assert rows[first]["renderer_cpu_percent"] == rows[second]["renderer_cpu_percent"] >= 0
    assert rows[first]["renderer_shared_with_tabs"] == rows[second]["renderer_shared_with_tabs"] == 1
    assert all(rows[t]["suspended"] for t in (idle, first, second, media))
    assert rows[idle]["last_resume"] == own[idle]["last_resume"]

    # Another session's page joins and leaves the process between snapshots.
    # The participant IDs at both ends are identical.
    with ThreadPoolExecutor(1) as pool:
        sampling = pool.submit(details, cpu_seconds=3)
        time.sleep(.5)
        temporary = json.loads(call("new_tab", session="other", url=pages[2], activate=False)["text"])["tab_id"]
        wait_for("transient renderer sharing", lambda: details()[first].get("shared_with_hidden"), 2)
        mixed = details()
        hidden(mixed[first])
        hidden(details(mine=True)[second])
        protected(mixed[temporary])
        call("close_tab", session="other", tab_id=temporary)
        assert temporary not in details()
        assert not sampling.done()
        changed = sampling.result()
    assert changed[first]["renderer_shared_with_tabs"] == 1, changed[first]
    assert "renderer_cpu_percent" not in changed[first] and "renderer_pid" not in changed[first], changed[first]
    assert changed[idle]["renderer_cpu_percent"] >= 0, changed[idle]
    print("Transient sharing invalidated only the affected renderer", flush=True)

    agent("other", "mute", tab=media, muted=False)
    agent("other", "perform", tab=batch_media, actions=[{"action":"mute", "muted":False}], snapshot=False)
    agent("other", "perform", tab=batch_go, actions=[{"action":"go", "url":pages[1]}], snapshot=False)
    for tab, command in [(idle, "go_back"), (first, "go_forward"), (second, "reload")]:
        call(command, session="cpu", tab_id=tab)
    def resumed():
        rows = {**details(mine=True), **details("other", mine=True)}
        return all((rows[t]["last_resume"] or {}).get("cause") ==
                   ("media" if t in (media, batch_media) else "navigation")
                   for t in (idle, first, second, media, batch_media, batch_go))
    wait_for("confirmed media and navigation resumes", resumed, 5)
    print("Standalone, batch and legacy wake causes verified", flush=True)

    # Use the packaged window's real menu and address suggestions while the
    # original two pages share a renderer with the sleeping target tabs.
    suggest, menu = [cpu_open(agent, "cpu", query, url=pages[2] + "?" + query, snapshot=False)
                     for query in ("switchfixture", "menufixture")]
    call("activate_tab", session="cpu", tab_id=personal[0])
    wait_for("sleeping takeover tabs", lambda: all(details()[t]["suspended"] for t in (suggest, menu)), 70)
    group = details()
    assert group[first]["renderer_pid"] == group[menu]["renderer_pid"] == group[suggest]["renderer_pid"]
    window, key, unmute = takeover_controls(pid, wait_for)
    with ThreadPoolExecutor(1) as pool:
        sampling = pool.submit(details, cpu_seconds=3)
        time.sleep(.5)
        unmute(group[menu]["position"] - 1, len(group))
        wait_for("unmute from the tab menu", lambda: not details()[menu]["muted"], 5)
        assert not sampling.done()
        taken = sampling.result()
    assert not taken[menu]["important"] and not taken[menu]["suspended"], taken[menu]
    assert taken[menu]["owner_relation"] == "mine" and taken[menu]["renderer_pid"], taken[menu]
    print("Menu unmute preserved ownership and renderer visibility", flush=True)
    # The blank tab focuses its empty address bar. Search is first, the open
    # tab with the unique query is second.
    call("activate_tab", session="cpu", tab_id=personal[0])
    time.sleep(.2)
    for char in "SWITCHFIXTURE":
        key(window, ord(char))
    time.sleep(.2)
    for vk in (0x28, 0x28, 0x0D):
        key(window, vk)
    wait_for("address suggestion selection", lambda: details()[suggest]["active"], 5)
    taken = details()
    assert not taken[suggest]["important"] and not taken[suggest]["suspended"], taken[suggest]
    # Viewing a tab is not a takeover. Hold it explicitly for the check below.
    preview = agent("cpu", "cleanup", preview=True)
    assert not preview["closed"] and suggest in preview["would_close"], preview
    assert menu in preview["would_close"], preview
    agent("cpu", "review_tab", tab=menu, keep=True)
    agent("cpu", "review_tab", tab=suggest, keep=True)
    for tab in (first, second):
        agent("cpu", "review_tab", tab=tab, keep=True)
    kept = agent("cpu", "cleanup")
    assert set(kept["kept_important_or_busy"]) == {first, second, suggest, menu}, kept
    assert {r["tab"] for r in kept["kept_for_review"]} == {first, second, suggest, menu}, kept
    for tab in (first, second):
        agent("cpu", "review_tab", tab=tab, keep=False)
    print("Viewing preserved agent ownership and the cleanup preview left tabs open", flush=True)
    call("activate_tab", session="cpu", tab_id=personal[0])
    call("close_page", session="cpu", tab_id=suggest)
    call("close_page", session="cpu", tab_id=menu)
    assert details()[first]["renderer_shared_with_tabs"] == 1

    # A busy personal page joins the idle agent pair. Even a full inventory
    # must withhold PID, CPU and count.
    activate(0)
    call("execute_js", session="cpu", tab_id=personal[1], script=burn)
    try:
        shared = details(cpu_seconds=2)
    finally:
        call("execute_js", session="cpu", tab_id=personal[1], script="clearInterval(window.burn)")
    check_personal(shared)
    for tab in (first, second):
        assert shared[tab]["suspended"]
        hidden(shared[tab])
    print("Busy personal page withheld PID, CPU and count from both sleeping tabs", flush=True)
    for session in ("cpu", "other"):
        agent(session, "cleanup")


def save_window_png(hwnd, path):
    """The window's own pixels as PNG, as tools/capture-shell.ps1 takes them."""
    import ctypes
    import struct
    from ctypes import wintypes
    user = ctypes.WinDLL("user32", use_last_error=True)
    gdi = ctypes.WinDLL("gdi32", use_last_error=True)
    handle = ctypes.c_void_p
    user.GetClientRect.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.RECT)]
    user.GetDC.restype, user.GetDC.argtypes = handle, [wintypes.HWND]
    user.ReleaseDC.argtypes = [wintypes.HWND, handle]
    user.PrintWindow.argtypes = [wintypes.HWND, handle, wintypes.UINT]
    gdi.CreateCompatibleDC.restype, gdi.CreateCompatibleDC.argtypes = handle, [handle]
    gdi.CreateCompatibleBitmap.restype = handle
    gdi.CreateCompatibleBitmap.argtypes = [handle, ctypes.c_int, ctypes.c_int]
    gdi.SelectObject.restype, gdi.SelectObject.argtypes = handle, [handle, handle]
    gdi.GetDIBits.argtypes = [handle, handle, wintypes.UINT, wintypes.UINT, ctypes.c_void_p,
                              ctypes.c_void_p, wintypes.UINT]
    gdi.DeleteObject.argtypes = [handle]
    gdi.DeleteDC.argtypes = [handle]
    client = wintypes.RECT()
    assert user.GetClientRect(hwnd, ctypes.byref(client))
    width, height = client.right, client.bottom
    screen = user.GetDC(None)
    dc = gdi.CreateCompatibleDC(screen)
    bitmap = gdi.CreateCompatibleBitmap(screen, width, height)
    previous = gdi.SelectObject(dc, bitmap)
    try:
        assert user.PrintWindow(hwnd, dc, 3), "cannot print the window"
        gdi.SelectObject(dc, previous)
        # A top-down 32-bit BITMAPINFOHEADER, then room for the colour table GetDIBits may write.
        header = struct.pack("<IiiHHIIiiII", 40, width, -height, 1, 32, 0, 0, 0, 0, 0, 0)
        info = ctypes.create_string_buffer(header + bytes(1024))
        pixels = ctypes.create_string_buffer(width * height * 4)
        assert gdi.GetDIBits(dc, bitmap, 0, height, pixels, info, 0) == height
    finally:
        gdi.DeleteObject(bitmap)
        gdi.DeleteDC(dc)
        user.ReleaseDC(None, screen)
    raw = pixels.raw
    rows = []
    for y in range(height):
        bgra = raw[y * width * 4:(y + 1) * width * 4]
        rgb = bytearray(width * 3)
        rgb[0::3], rgb[1::3], rgb[2::3] = bgra[2::4], bgra[1::4], bgra[0::4]
        rows.append(b"\x00" + bytes(rgb))

    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(rgb_png(width, height, b"".join(rows)))


def check_approval(call, pid, wait_for):
    """Agents asking before a sensitive task, on the runner's real desktop: one notice in the
    corner above other windows that never takes the focus, requests stacked behind each other
    and spread out by a click, clear of Tachyon Desk's notice, answered by their own buttons."""
    import ctypes
    import threading
    from ctypes import wintypes
    user = ctypes.WinDLL("user32", use_last_error=True)
    user.GetWindowLongPtrW.restype = ctypes.c_ssize_t
    user.GetWindowLongPtrW.argtypes = [wintypes.HWND, ctypes.c_int]
    user.GetForegroundWindow.restype = wintypes.HWND
    user.GetWindow.restype = wintypes.HWND
    user.GetWindow.argtypes = [wintypes.HWND, wintypes.UINT]
    user.GetWindowRect.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.RECT)]
    user.GetClientRect.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.RECT)]
    user.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
    user.IsWindowVisible.argtypes = [wintypes.HWND]
    user.GetDpiForWindow.argtypes = [wintypes.HWND]
    user.SendMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
    user.SystemParametersInfoW.argtypes = [wintypes.UINT, wintypes.UINT, ctypes.c_void_p, wintypes.UINT]
    user.CreateWindowExW.restype = wintypes.HWND
    user.CreateWindowExW.argtypes = [wintypes.DWORD, wintypes.LPCWSTR, wintypes.LPCWSTR, wintypes.DWORD,
                                     ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int,
                                     wintypes.HWND, wintypes.HMENU, wintypes.HINSTANCE, wintypes.LPVOID]
    user.ShowWindow.argtypes = [wintypes.HWND, ctypes.c_int]
    user.DestroyWindow.argtypes = [wintypes.HWND]
    visit = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    quiet = 0x08000000 | 0x80 | 0x8  # never activated, out of Alt+Tab, topmost

    def notices():
        found = []

        def record(hwnd, _):
            owner = wintypes.DWORD()
            user.GetWindowThreadProcessId(hwnd, ctypes.byref(owner))
            if (owner.value == pid and user.IsWindowVisible(hwnd)
                    and user.GetWindowLongPtrW(hwnd, -20) & quiet == quiet):
                found.append(hwnd)
            return True
        assert user.EnumWindows(visit(record), 0)
        return found

    def bounds(hwnd, client=False):
        rect = wintypes.RECT()
        assert (user.GetClientRect if client else user.GetWindowRect)(hwnd, ctypes.byref(rect))
        return rect

    def ask(session, reason):
        replies = []
        thread = threading.Thread(target=lambda: replies.append(json.loads(
            call("request_approval", session=session, reason=reason)["text"])), daemon=True)
        thread.start()
        return thread, replies

    def click(hwnd, x, y):
        point = x | y << 16
        for message, buttons in [(0x200, 0), (0x201, 1), (0x202, 0)]:
            user.SendMessageW(hwnd, message, buttons, point)

    def height(hwnd):
        rect = bounds(hwnd)
        return rect.bottom - rect.top

    assert not notices()
    foreground = user.GetForegroundWindow()
    first = ask("approver", "Delete the Upload API key on create.roblox.com")
    notice = wait_for("approval notice", lambda: next(iter(notices()), None), 8)
    scale = user.GetDpiForWindow(notice) / 96
    px = lambda v: round(v * scale)  # noqa: E731
    try:
        call("request_approval", session="approver", reason="Ask twice at once")
        raise AssertionError("one agent showed two requests")
    except RuntimeError as err:
        assert "earlier request" in str(err), err
    work = wintypes.RECT()
    assert user.SystemParametersInfoW(0x30, 0, ctypes.byref(work), 0)
    one = bounds(notice)
    single = one.bottom - one.top
    assert abs(work.right - px(16) - one.right) <= 2 and abs(work.bottom - px(16) - one.bottom) <= 2, \
        ((work.right, work.bottom), (one.right, one.bottom))
    assert user.GetForegroundWindow() == foreground, "a notice took the focus"
    save_window_png(notice, Path("previews") / "approval-notice.png")

    # A second agent's request lies behind the first, its edge peeking out above it.
    second = ask("approver-2", "Remove the old card from the Steam account")
    wait_for("request behind the first", lambda: abs(height(notice) - single - px(8)) <= 1, 8)
    assert notices() == [notice] and bounds(notice).bottom == one.bottom
    assert user.GetForegroundWindow() == foreground, "a notice took the focus"
    save_window_png(notice, Path("previews") / "approval-notice-stack.png")

    # Tachyon Desk's PC notice in the corner pushes the stack above it, and stays on top.
    desk = user.CreateWindowExW(0x08000088, "STATIC", "Tachyon PC access", 0x80000000,
                                one.right - px(500), one.bottom - px(74), px(500), px(74),
                                None, None, None, None)
    assert desk
    try:
        user.ShowWindow(desk, 4)
        wait_for("notice above Tachyon Desk",
                 lambda: abs(bounds(notice).bottom - (one.bottom - px(74) - px(8))) <= 2, 8)
        below, steps = desk, 0
        while below and below != notice and steps < 200:
            below, steps = user.GetWindow(below, 2), steps + 1
        assert below == notice, "the notice covered Tachyon Desk's notice"
        user.ShowWindow(desk, 0)
        wait_for("notice back in the corner", lambda: bounds(notice).bottom == one.bottom, 8)
    finally:
        user.DestroyWindow(desk)

    # A click on the stack spreads it into a list under a header, the oldest at the top.
    click(notice, bounds(notice, client=True).right // 2, px(2))
    wait_for("spread-out list", lambda: height(notice) > 2 * single, 8)
    assert bounds(notice).bottom == one.bottom
    assert user.GetForegroundWindow() == foreground, "a notice took the focus"
    save_window_png(notice, Path("previews") / "approval-notice-list.png")
    right = bounds(notice, client=True).right
    client = bounds(notice, client=True)
    click(notice, right - px(25), client.bottom - px(1) - single // 2)  # the newer request's close button
    second[0].join(8)
    assert second[1] and second[1][0]["approved"] is False and second[1][0]["answer"] == "declined", second[1]
    # One request left folds the list back into its card.
    wait_for("single request again", lambda: height(notice) == single, 8)
    click(notice, right - px(82), single // 2)  # Allow
    first[0].join(8)
    assert first[1] and first[1][0]["approved"] is True, first[1]
    wait_for("answered notice to close", lambda: not notices(), 5)
    assert user.GetForegroundWindow() == foreground, "a notice took the focus"
    print("Approval requests stacked in one corner notice, spread into a list, kept clear of "
          "Tachyon Desk and the focus, and answered from their buttons", flush=True)


def takeover_controls(pid, wait_for):
    """Send messages only to the isolated Windows runner's own browser and tab menu."""
    import ctypes
    from ctypes import wintypes
    win = _Win32User()
    user = win._user
    window = main_window(pid)
    bounds = wintypes.RECT()
    assert user.GetClientRect(window, ctypes.byref(bounds))

    def key(hwnd, vk):
        post_key(user, hwnd, vk, user.MapVirtualKeyW(vk, 0), pause=.05)

    def popup():
        return next(win.popups(window), None)

    def unmute(index, count):
        x = tab_center(bounds.right, index, count)
        assert not popup()
        for msg, buttons in [(512, 0), (516, 2), (517, 0)]:
            assert user.PostMessageW(window, msg, buttons, x | (18 << 16))
            time.sleep(.08)
        menu = wait_for("tab menu", popup, 3)
        key(menu, ord("U"))
        key(menu, 0x0D)

    return window, key, unmute


def check_held_animations(call, wait_for):
    """Tachyon holds an endless animation between its steps and out of view
    (src/webview/animations.js). It has to look like the same animation left to Chromium, which the
    second of each pair is: Tachyon leaves one with a changed speed alone."""
    def js(script):
        return json.loads(call("execute_js", script=script)["text"])

    js("""(() => {
        const box = document.createElement('div');
        box.innerHTML = `<style>
            @keyframes tachyon-steps { from { background-position-x: 0px } to { background-position-x: 100px } }
            .steps { animation: tachyon-steps 1s steps(5) infinite }
            @keyframes tachyon-pulse { from { opacity: 0 } to { opacity: 1 } }
            .pulse { animation: tachyon-pulse 1s steps(5) infinite }
            .far { animation: tachyon-steps 1s infinite; position: absolute; top: 9000px; width: 50px; height: 50px }</style>
            <p class="steps"></p><p class="steps"></p><p class="pulse"></p><p class="pulse"></p><p class="far"></p><p class="far"></p>`;
        document.body.append(box);
        const pair = (name, property = 'backgroundPositionX') => [...box.querySelectorAll(name)].map((element, i) => {
            const one = { element, animation: element.getAnimations()[0], rounds: 0,
                          x: () => parseFloat(getComputedStyle(element)[property]) };
            if (i) one.animation.playbackRate = 1.00001;
            element.addEventListener('animationiteration', () => one.rounds++);
            return one;
        });
        const shimmer = pair('.steps'), [rests, runs] = pair('.far');
        window.steps = { box, shimmer, held: shimmer[0], rests, runs, pulse: pair('.pulse', 'opacity') };
        return 1;
    })()""")
    for kind, values in ("shimmer", [0, 20, 40, 60, 80]), ("pulse", [0, .2, .4, .6, .8]):
        wait_for(f"a stepped {kind} to be held", lambda: js(f"steps.{kind}[0].animation.playbackRate") == 0, 10)
        assert js(f"steps.{kind}[1].animation.playbackRate") == 1.00001
        js("""(() => {
            const [held, native] = steps.KIND, end = performance.now() + 3000;
            const seen = { frames: 0, same: 0, values: [], held: held.rounds, native: native.rounds };
            steps.seen = null;
            requestAnimationFrame(function look() {
                const x = held.x();
                seen.frames++;
                seen.same += x === native.x();
                if (!seen.values.includes(x)) seen.values.push(x);
                if (performance.now() < end) { requestAnimationFrame(look); return; }
                seen.held = held.rounds - seen.held;
                seen.native = native.rounds - seen.native;
                steps.seen = seen;
            });
            return 1;
        })()""".replace("KIND", kind))
        seen = wait_for(f"three seconds of a stepped {kind}", lambda: js("steps.seen"), 15)
        print(f"Held {kind} against Chromium's", seen, flush=True)
        assert sorted(seen["values"]) == values, seen
        assert seen["same"] >= .8 * seen["frames"], seen
        assert seen["native"] >= 2 and abs(seen["held"] - seen["native"]) <= 1, seen
    # The page's own CSS still pauses and resumes it.
    paused = js("steps.held.element.style.animationPlayState = 'paused', steps.held.x()")
    time.sleep(1.3)
    assert js("[steps.held.x(), steps.held.animation.playState]") == [paused, "paused"]
    js("steps.held.element.style.animationPlayState = 'running', 1")
    wait_for("a resumed animation to move", lambda: js("steps.held.x()") != paused, 5)
    wait_for("a resumed animation to be held", lambda: js("steps.held.animation.playbackRate") == 0, 5)
    print("A held stepped animation looks like Chromium's own", flush=True)

    # Out of view an animation rests, and still tells the page of each round.
    wait_for("an animation out of view to rest", lambda: js("steps.rests.animation.playbackRate") == 0, 5)
    assert js("steps.runs.animation.playbackRate") == 1.00001
    before = js("[steps.rests.rounds, steps.runs.rounds]")
    time.sleep(3)
    rests, runs = (after - first for after, first in zip(js("[steps.rests.rounds, steps.runs.rounds]"), before))
    assert runs >= 2 and abs(rests - runs) <= 1, (rests, runs)
    js("steps.rests.element.scrollIntoView(), 1")
    wait_for("an animation in view to run again", lambda: js("steps.rests.animation.playbackRate") == 1, 5)
    apart = js("Math.abs(steps.rests.animation.currentTime - steps.runs.animation.currentTime)")
    assert apart < 50, f"{apart} ms from where Chromium is"
    js("scrollTo(0, 0), 1")
    wait_for("an animation to rest again", lambda: js("steps.rests.animation.playbackRate") == 0, 5)
    js("steps.box.remove(), delete window.steps, 1")
    print("An animation out of view rests and comes back where Chromium's own is", flush=True)


def check_windows_page_input(pid, pages, activate, call, wait_for, state, log):
    """Keys a page leaves alone, and the mouse's back and forward buttons, reach the browser."""
    import ctypes
    from ctypes import wintypes
    win = _Win32User()
    user = win._user

    def size(hwnd):
        bounds = wintypes.RECT()
        user.GetClientRect(hwnd, ctypes.byref(bounds))
        return bounds.right, bounds.bottom

    def page_widget():
        """Chromium's window for the page on screen, which takes its keys and clicks: the
        largest visible one in any of the browser's windows."""
        tops = [h for h in win.iter_windows() if win.owner_pid(h) == pid and win.is_visible(h)]
        found = []
        for top in tops:
            for hwnd in win.iter_children(top):
                if win.class_name(hwnd).startswith("Chrome_WidgetWin_") and win.is_visible(hwnd):
                    w, h = size(hwnd)
                    found.append((w * h, hwnd))
        if not found:
            def tree(hwnd):
                return [(win.class_name(h), size(h), win.is_visible(h)) for h in win.iter_children(hwnd)]
            print("Browser windows", [(win.class_name(h), size(h), tree(h)) for h in tops], flush=True)
        assert found, "No visible Chromium widget for the page"
        return max(found)[1]

    def js(script):
        return call("execute_js", script=script)["text"]

    def second_document(*, reloaded=False):
        script = "document.title === 'Page 1' && document.readyState === 'complete'"
        if reloaded:
            script += (" && typeof window.keyMarker === 'undefined'"
                       " && performance.getEntriesByType('navigation')[0].type === 'reload'")
        try:
            return js(script) == "true"
        except RuntimeError as error:
            if any(reason in str(error) for reason in ("Tab is loading", "Execution context was destroyed",
                                                       "Cannot find context")):
                return False
            raise

    def active_title():
        return next(t["title"] for t in state()["tabs"] if t["active"])

    def key(vk, scan):
        post_key(user, page_widget(), vk, scan)

    activate(0)
    # A page that uses F5 itself keeps it, as in Chrome.
    js("""window.keyMarker = 1; window.sawF5 = 0;
          addEventListener('keydown', e => { if (e.key === 'F5') { window.sawF5++; e.preventDefault(); } })""")
    key(0x74, 0x3F)  # F5
    wait_for("the page to see F5", lambda: js("window.sawF5") == "1", 6)
    time.sleep(1)
    assert js("window.keyMarker") == "1", "The browser reloaded a page that kept F5"
    print("A page kept its own F5", flush=True)
    # A document that leaves F5 alone gets reloaded by it.
    call("execute_js", script=f"location.href = {json.dumps(pages[1])}")
    wait_for("the second page", lambda: active_title() == "Page 1")
    wait_for("the second document", second_document)
    js("window.keyMarker = 2")
    assert js("window.keyMarker") == "2", "F5 marker was not set"
    key(0x74, 0x3F)  # F5
    wait_for("F5 to reload the page", partial(second_document, reloaded=True), 10)
    print("An F5 the page left alone reloaded it", flush=True)

    # Mouse back and forward buttons: Chromium leaves them to Windows, which sends a browser
    # command up to the browser window.
    def x_button(which):
        widget = page_widget()
        at = 40 | 40 << 16
        assert user.PostMessageW(widget, 0x020B, which << 16 | (0x20 if which == 1 else 0x40), at)
        assert user.PostMessageW(widget, 0x020C, which << 16, at)

    x_button(1)  # XBUTTON1: back
    wait_for("the back button", lambda: active_title() == "Page 0", 10)
    x_button(2)  # XBUTTON2: forward
    wait_for("the forward button", lambda: active_title() == "Page 1", 10)
    print("Mouse back and forward buttons navigated the page", flush=True)

    # Find in page, end to end: F3 in the page opens the find bar, what is typed there is looked
    # for in the page, and Esc closes the bar and gives the keys back to the page.
    wait_for("the page document", second_document)
    window = main_window(pid)
    key(0x72, 0x3D)  # F3
    time.sleep(1)
    scan = {"t": 0x14, "a": 0x1E, "c": 0x2E, "h": 0x23, "y": 0x15, "o": 0x18, "n": 0x31}

    def press(vk, sc):
        # Down, then up a moment later as a keyboard sends them: the window's own message loop
        # turns the press into the typed character in between.
        post_key(user, window, vk, sc, hold=.04, pause=.04)

    for letter in "tachyon":
        press(ord(letter.upper()), scan[letter])
    time.sleep(1)
    press(0x1B, 0x01)  # Esc
    def find_log():
        text = log.read_text(encoding="utf-8", errors="replace")
        return [line for line in text.splitlines() if "find in page" in line]

    try:
        # The heading, "Tachyon page 1", holds the one match.
        wait_for("find in page to find the match and close",
                 lambda: any(line.endswith("find in page closed, 1 matches") for line in find_log()), 10)
        wait_for("the page to have the keys again", lambda: js("document.hasFocus()") == "true", 6)
    except RuntimeError:
        print("Find in page log", find_log(), flush=True)
        raise
    print("F3 opened find in page, typing found the match, Esc gave the page its keys back",
          flush=True)


def check_agent_downloads(pid, pages, call, wait_for, root):
    """Exercise direct agent downloads: url, save_to, overwrite, sticky save_dir, cancel, and 404."""
    import threading
    release_slow = threading.Event()

    class Files(BaseHTTPRequestHandler):
        def do_GET(self):
            if self.path == "/page":
                body = (
                    b"<!doctype html><title>Agent DL</title>"
                    b"<button id='dl' style='width:120px;height:40px'>Download</button>"
                    b"<script>let n=0;document.getElementById('dl').onclick=()=>{"
                    b"const a=document.createElement('a');a.download='clicked.txt';"
                    b"a.href=URL.createObjectURL(new Blob(['click-'+(++n)],{type:'text/plain'}));"
                    b"a.click();};</script>"
                )
                self.send_response(200)
                self.send_header("Content-Type", "text/html")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
            elif self.path == "/v1":
                self.send_response(200)
                self.send_header("Content-Type", "text/plain")
                self.send_header("Content-Disposition", 'attachment; filename="report.txt"')
                self.send_header("Content-Length", "8")
                self.end_headers()
                self.wfile.write(b"hello-v1")
            elif self.path == "/v2":
                self.send_response(200)
                self.send_header("Content-Type", "text/plain")
                self.send_header("Content-Disposition", 'attachment; filename="report.txt"')
                self.send_header("Content-Length", "8")
                self.end_headers()
                self.wfile.write(b"hello-v2")
            elif self.path == "/slow":
                self.send_response(200)
                self.send_header("Content-Type", "application/octet-stream")
                self.send_header("Content-Disposition", 'attachment; filename="slow.bin"')
                self.send_header("Content-Length", "65537")
                self.end_headers()
                try:
                    self.wfile.write(b"z" * 65536)
                    self.wfile.flush()
                    release_slow.wait(30)
                    self.wfile.write(b"!")
                except OSError:
                    pass
            else:
                self.send_response(404)
                self.send_header("Content-Length", "9")
                self.end_headers()
                self.wfile.write(b"not found")

    def dl(name, **args):
        return json.loads(call(name, session="agent-dl", **args)["text"])

    out_dir = root / "agent-downloads"
    exact = out_dir / "custom" / "report.txt"
    sticky = out_dir / "sticky"
    slow_file = out_dir / "slow.bin"
    missing_file = out_dir / "missing.bin"
    with serve(Files) as origin:
        tab = None
        try:
            opened = dl("open", url=f"{origin}/page")
            tab = opened["tab"]

            # 1. Explicit URL download to exact save_to path without Save As.
            first = dl("downloads", tab=tab, url=f"{origin}/v1", save_to=str(exact), timeout=10000)
            assert first["state"] == "Completed", first
            assert Path(first["path"]).resolve() == exact.resolve(), first
            assert exact.read_bytes() == b"hello-v1"
            assert "filename" not in first, first
            assert first.get("mime_type") == "text/plain", first
            assert first.get("url") == f"{origin}/v1", first

            # 2. Collision rejected unless overwrite=true.
            try:
                dl("downloads", tab=tab, url=f"{origin}/v2", save_to=str(exact), timeout=5000)
            except RuntimeError as err:
                assert "File exists; pass overwrite=true" in str(err), err
            else:
                raise AssertionError("Expected collision error without overwrite=true")
            assert exact.read_bytes() == b"hello-v1"

            overwritten = dl("downloads", tab=tab, url=f"{origin}/v2", save_to=str(exact),
                             overwrite=True, timeout=10000)
            assert overwritten["state"] == "Completed", overwritten
            assert exact.read_bytes() == b"hello-v2"

            # 3. Sticky save_dir routes page-triggered downloads and deduplicates collisions.
            configured = dl("downloads", tab=tab, save_dir=str(sticky))
            assert Path(configured["save_dir"]).resolve() == sticky.resolve(), configured
            for _ in range(2):
                dl("click", tab=tab, selector="#dl", snapshot=False)
            def both_sticky_done():
                done = [
                    d for d in dl("downloads", tab=tab)
                    if d["state"] == "Completed" and Path(d["path"]).parent.resolve() == sticky.resolve()
                ]
                return len(done) == 2 and (sticky / "clicked.txt").is_file() and (sticky / "clicked (1).txt").is_file()
            try:
                wait_for("both sticky save_dir downloads", both_sticky_done, 10)
            except Exception:
                print("Sticky downloads history", dl("downloads", tab=tab), flush=True)
                print("Sticky dir listing", sorted(p.name for p in sticky.iterdir()) if sticky.exists() else [], flush=True)
                raise
            contents = {(sticky / "clicked.txt").read_bytes(), (sticky / "clicked (1).txt").read_bytes()}
            assert contents == {b"click-1", b"click-2"}, contents

            # 4. Cancel an in-progress download started with wait=false.
            started = dl("downloads", tab=tab, url=f"{origin}/slow", save_to=str(slow_file),
                         wait=False, timeout=10000)
            assert started["state"] == "InProgress", started
            canceled = dl("downloads", cancel=started["id"])
            if canceled["state"] == "InProgress":
                canceled = dl("downloads", wait_for=started["id"], timeout=5000)
            assert canceled["state"] == "Canceled", canceled

            # 5. HTTP 404 reports Interrupted promptly instead of hanging.
            failed = dl("downloads", tab=tab, url=f"{origin}/missing", save_to=str(missing_file),
                        timeout=10000)
            assert failed["state"] == "Interrupted" and failed.get("error"), failed
            assert not missing_file.exists()

            # None of these agent downloads should have left a Save As dialog open.
            dialogs = [w for w in describe_save_dialogs(pid)["windows"] if w["class"] == "#32770"]
            assert not dialogs, dialogs
        finally:
            release_slow.set()
            if tab is not None:
                call("close_tab", session="agent-dl", tab_id=tab)
    print("Direct agent downloads (url, save_to, overwrite, save_dir, cancel, 404) passed without Save As",
          flush=True)


def check_takeover_download(pid, pages, call, wait_for, root, process=None):
    """Keep an agent transfer running across a trusted click and a personal download."""
    import threading
    finish = threading.Event()

    class Transfer(BaseHTTPRequestHandler):
        def do_GET(self):
            self.send_response(200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Content-Disposition", 'attachment; filename="before-takeover.txt"')
            self.send_header("Content-Length", "65537")
            self.end_headers()
            self.wfile.write(b"x" * 65536)
            finish.wait(30)
            self.wfile.write(b"y")

    def owner(name, **args):
        return json.loads(call(name, session="transfer", **args)["text"])

    opened = owner("open", url=pages[0], activate=True)
    tab = opened["tab"]
    def current():
        return next(t for t in owner("tabs", mine=True)["tabs"] if t["tab"] == tab)
    assert current()["active"] and not current()["important"]
    with serve(Transfer) as origin:
        try:
            call("execute_js", session="transfer", tab_id=tab,
                 script=f"location.href='{origin}/start'; true")
            save_attempts = {}
            def started():
                confirm_save(pid, attempts=save_attempts)
                return next((d for d in owner("downloads") if d["received"] > 0), None)
            try:
                transfer = wait_for("first download in progress", started, 15)
            except Exception:
                log_save_dialog_diagnostics(pid)
                raise
            assert not save_attempts, "Untouched agent tab should not open Save As"
            assert transfer["state"] == "InProgress" and not current()["important"]
            # Windows can leave keyboard focus on the shell after Save As.
            # Click the exact renderer directly, outside MCP's agent input guard.
            cdp_input(root, {"id": opened["cdp_target"]}, [
                ("Input.dispatchMouseEvent", {"type": event, "x": 30, "y": 30, "button": "left", "clickCount": 1})
                for event in ("mousePressed", "mouseReleased")
            ], timeout=10)
            wait_for("takeover by click", lambda: current()["important"], 6)
            assert owner("close_agent_tabs")["closed"] == 0
        finally:
            finish.set()
    before = owner("downloads", wait_for=transfer["id"], timeout=8000)
    assert before["state"] == "Completed" and before["received"] == 65537, before
    owner("go", tab=tab, url=pages[1])
    wait_for("personal navigation", lambda: current()["title"] == "Page 1")
    assert current()["important"]
    # Before takeover, the untouched agent tab saved directly to Downloads without Save As.
    # After takeover, the personal download opens Save As and should default to Downloads.
    personal_target = Path(before["path"]).with_name("after-takeover.txt")
    fallback_home = Path.home() / "after-takeover.txt"
    for candidate in {personal_target, fallback_home}:
        assert not candidate.exists(), candidate
    call("execute_js", session="transfer", tab_id=tab, script="""
        const link = document.createElement('a');
        link.download = 'after-takeover.txt';
        link.href = URL.createObjectURL(new Blob(['personal file'], {type:'text/plain'}));
        link.click(); true
    """)
    save_attempts = {}
    def saved():
        confirm_save(pid, attempts=save_attempts)
        assert owner("downloads") == [before], "Personal download reached agent history"
        if personal_target.is_file():
            return personal_target
        if fallback_home != personal_target and fallback_home.is_file():
            raise AssertionError(f"Save As defaulted to {fallback_home} instead of {personal_target}")
        return None
    try:
        proc = process if process is not None else wait_for.args[0]
        personal = wait_for_save(proc, "personal file saved", saved, pid, save_attempts, timeout=15, modal_timeout=90)
    except Exception:
        print("Takeover download paths", {"before": before, "target": str(personal_target), "home": str(fallback_home)}, flush=True)
        try:
            dl_lines = [line for line in (root / "tachyon.log").read_text(encoding="utf-8", errors="replace").splitlines()
                        if "download " in line.lower()]
            print("Download log lines", dl_lines[-30:], flush=True)
        except Exception as err:
            print("Download log lines failed", err, flush=True)
        log_save_dialog_diagnostics(pid)
        raise
    assert save_attempts, "Expected Save As dialog for personal download after takeover"
    assert personal.read_bytes() == b"personal file"
    assert owner("downloads", tab=tab) == [before]
    from smoke_pacing import close_after_input
    close_after_input(call, "transfer", tab, wait_for)
    print("Transfer kept its owner and the file downloaded after takeover stayed private", flush=True)


def solid_png(width, height, rgb):
    return rgb_png(width, height, (b"\x00" + bytes(rgb) * width) * height)


def rgb_png(width, height, raw):
    import struct
    import zlib

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)) +
            chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b""))


def png_pixels(data):
    # Enough of PNG for Chromium screenshots: 8-bit RGB or RGBA, not interlaced.
    import struct
    import zlib
    assert data[:8] == b"\x89PNG\r\n\x1a\n"
    pos, packed = 8, b""
    while pos < len(data):
        size, kind = struct.unpack(">I4s", data[pos:pos + 8])
        body = data[pos + 8:pos + 8 + size]
        if kind == b"IHDR":
            width, height, depth, color, _, _, interlace = struct.unpack(">IIBBBBB", body)
        elif kind == b"IDAT":
            packed += body
        pos += 12 + size
    assert depth == 8 and color in (2, 6) and not interlace, (depth, color, interlace)
    step = 3 if color == 2 else 4
    raw, stride, pixels, prev, i = zlib.decompress(packed), width * step, [], bytearray(width * step), 0
    for _ in range(height):
        kind, line = raw[i], bytearray(raw[i + 1:i + 1 + stride])
        i += 1 + stride
        for x in range(stride):
            a = line[x - step] if x >= step else 0
            b, c = prev[x], prev[x - step] if x >= step else 0
            if kind == 1:
                line[x] = (line[x] + a) & 255
            elif kind == 2:
                line[x] = (line[x] + b) & 255
            elif kind == 3:
                line[x] = (line[x] + (a + b) // 2) & 255
            elif kind == 4:
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                line[x] = (line[x] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 255
        pixels += [tuple(line[x:x + 3]) for x in range(0, stride, step)]
        prev = line
    return width, height, pixels


def check_drag(root, personal, activate):
    # Synthetic pages only: native drag and drop, a target that refuses it, a slider-like box
    # that follows pointer events, and a box nothing listens to.
    ok = partial(native_content, root, "drag")
    page = """<!doctype html><title>Drag</title>
        <style>body{margin:0;height:3000px}div{position:absolute;width:80px;height:60px;user-select:none}</style>
        <div id="card" draggable="true" style="left:10px;top:20px">Card</div>
        <div id="folder" style="left:300px;top:20px">Folder</div>
        <div id="closed" style="left:300px;top:120px">Closed</div>
        <div id="knob" style="left:10px;top:220px">Knob</div>
        <div id="still" style="left:10px;top:320px">Still</div>
        <div id="leave" style="left:10px;top:120px">Leave</div>
        <div id="far" style="left:10px;top:2600px">Far</div>
        <script>
        window.seen = [];
        const $ = id => document.getElementById(id), log = name => seen.push(name);
        $('card').ondragstart = e => { e.dataTransfer.setData('text/plain', 'card-7'); log('dragstart'); };
        $('card').ondragend = () => log('dragend');
        $('folder').ondragenter = $('folder').ondragover = e => e.preventDefault();
        $('folder').ondrop = e => { e.preventDefault(); log('drop ' + e.dataTransfer.getData('text/plain')); };
        const knob = $('knob');
        let grip = null;
        knob.onpointerdown = e => { knob.setPointerCapture(e.pointerId); grip = e.clientX - knob.offsetLeft; };
        knob.onpointermove = e => { if (grip != null) knob.style.left = e.clientX - grip + 'px'; };
        knob.onpointerup = () => { grip = null; log('released'); };
        $('leave').onpointerdown = () => setTimeout(() => location.href = 'next.html', 300);
        </script>"""
    site = root / "drag"
    site.mkdir()
    (site / "drag.html").write_text(page, encoding="utf-8")
    (site / "next.html").write_text("""<!doctype html><title>Next</title><body style="height:900px"><script>
        window.got = [];
        for (const name of ['mousedown', 'mouseup', 'click', 'drop'])
          addEventListener(name, e => got.push([name, e.clientX]), true);
        </script>""", encoding="utf-8")
    with serve(partial(SimpleHTTPRequestHandler, directory=site)) as origin:
        tab = json.loads(ok("open", url=f"{origin}/drag.html", label="Drag")[0]["text"])["tab"]

        def js(script):
            return json.loads(ok("evaluate", tab=tab, script=script)[1]["text"])

        def drag(start, end, **args):
            js("seen.length = 0; true")
            result = json.loads(ok("drag", tab=tab, snapshot=False, **{"from": start, "to": end}, **args)[1]["text"])
            return result, js("seen")

        result, seen = drag({"selector": "#card"}, {"selector": "#folder"})
        assert (result["drag"], result["reaction"]) == ("native", "dropped"), (result, seen)
        assert seen == ["dragstart", "drop card-7", "dragend"], (result, seen)
        result, seen = drag({"selector": "#card"}, {"selector": "#closed"}, steps=1)
        assert (result["drag"], result["reaction"]) == ("native", "drop_refused"), (result, seen)
        assert "did not accept" in result["notice"] and seen == ["dragstart", "dragend"], (result, seen)
        result, seen = drag({"selector": "#knob"}, {"x": 250, "y": 250}, steps=20)
        assert (result["drag"], result["reaction"], result["steps"]) == ("pointer", "changed", 20), (result, seen)
        assert seen == ["released"] and js("document.querySelector('#knob').offsetLeft") == 210, (result, seen)
        result, seen = drag({"selector": "#still"}, {"x": 250, "y": 350})
        assert result["reaction"] == "none" and "did not react" in result["notice"] and not seen, (result, seen)
        # Neither a page's own next drag nor the button state is left changed.
        steps = [{"action": "drag", "from": {"selector": "#card"}, "to": {"selector": "#folder"}},
                 {"action": "drag", "from": {"x": 220, "y": 250}, "to": {"x": 40, "y": 250}}]
        js("seen.length = 0; true")
        batch = [json.loads(b["text"]) for b in ok("perform", tab=tab, actions=steps, snapshot=False)[1:]]
        assert [b["result"]["reaction"] for b in batch] == ["dropped", "changed"], batch
        assert js("seen") == ["dragstart", "drop card-7", "dragend", "released"], batch
        for target, args, message in [
                (tab, {"from": {"selector": "#card"}, "to": {"selector": "#far"}}, "in the viewport at once"),
                (personal, {"from": {"x": 5, "y": 5}, "to": {"x": 50, "y": 50}}, "tabs this session opened")]:
            reply = native_exchange(root, "drag", "drag", {"tab": target, "snapshot": False, **args})[3]
            assert reply.get("isError") and message in str(reply), str(reply)[:1500]
        # A fixed point never scrolls the page, and looking for the far box did.
        js("scrollTo(0, 0); true")
        # The page leaves during the drag. The next one gets the release, away from the target.
        reply = native_exchange(root, "drag", "drag", {
            "tab": tab, "snapshot": False, "steps": 100, "from": {"selector": "#leave"}, "to": {"x": 250, "y": 150}})[3]
        assert reply.get("isError") and "Drag " in str(reply), str(reply)[:1500]
        ok("wait", tab=tab, ready={"url": "next.html"})
        assert js("document.title === 'Next'") and all(x < 200 for _, x in js("got")), js("got")
        ok("close_tab", tab=tab)

        # Someone presses a key in the open tab during a drag. Another DevTools client stands in
        # for them: its input is as trusted as a person's and not known as the agent's.
        page = f"{origin}/drag.html?taken"
        tab = json.loads(ok("open", url=page, label="Drag", activate=True)[0]["text"])["tab"]
        with ThreadPoolExecutor(max_workers=1) as pool:
            running = pool.submit(native_exchange, root, "drag", "drag", {
                "tab": tab, "snapshot": False, "steps": 600, "from": {"selector": "#knob"}, "to": {"x": 400, "y": 250}})
            # The observer must not start another agent action on the same tab.
            moved = """new Promise((resolve, reject) => {
                const knob = document.querySelector('#knob');
                const observer = new MutationObserver(check);
                const timer = setTimeout(() => {
                    observer.disconnect();
                    reject(Error('The drag never moved'));
                }, 10000);
                function check() {
                    if (knob.offsetLeft <= 12) return;
                    clearTimeout(timer);
                    observer.disconnect();
                    resolve(true);
                }
                observer.observe(knob, {attributes:true, attributeFilter:['style']});
                check();
            })"""
            commands = [("Runtime.evaluate", {"expression": moved, "awaitPromise": True})]
            commands.extend(("Input.dispatchKeyEvent", {"type": kind, "key": "a", "code": "KeyA",
                             "windowsVirtualKeyCode": 65}) for kind in ("rawKeyDown", "keyUp"))
            try:
                cdp_input(root, {"url": page}, commands, 15)
            except (subprocess.CalledProcessError, subprocess.TimeoutExpired):
                if running.done():
                    raise AssertionError(str(running.result()[3])[:1500])
                raise
            reply = running.result(timeout=20)[3]
        assert reply.get("isError") and "Stopped by the user" in str(reply), str(reply)[:1500]
        assert js("seen") == ["released"], "The button stayed down after the takeover"
        assert js("document.querySelector('#knob').offsetLeft") < 300
        assert js("Symbol.for('tachyon.drag.v1') in window") is False
        activate()
        ok("close_tab", tab=tab, force=True)
        # A second client delivers delayed input of the same kind as a real
        # agent dispatch. Agent input alone must leave the tab unclaimed.
        for kind, method, events in [
                ("wheel", "Input.dispatchMouseEvent",
                 [{"type": "mouseWheel", "x": 100, "y": 120, "deltaX": 0, "deltaY": 30}]),
                ("key", "Input.dispatchKeyEvent",
                 [{"type": t, "key": "a", "code": "KeyA", "windowsVirtualKeyCode": 65}
                  for t in ("rawKeyDown", "keyUp")])]:
            page = f"{origin}/drag.html?queued-{kind}"
            tab = json.loads(ok("open", url=page, label="Delayed input", activate=True)[0]["text"])["tab"]

            def taken():
                listing = json.loads(ok("tabs", mine=True, details=True)[0]["text"])
                return next(row for row in listing["tabs"] if row["tab"] == tab).get("important", False)

            for event in events:
                ok("devtools", tab=tab, method=method, params=event)
            assert not taken(), kind
            cdp_input(root, {"url": page}, [(method, dict(event, timestamp="queued")) for event in events], 15)
            assert taken(), kind
            activate()
            ok("close_tab", tab=tab, force=True)
        print("A drag ended with its page and with the user's key, and let go of the button", flush=True)
        print("Native and pointer drags landed, refused and ignored ones were reported, and the user's tab was refused",
              flush=True)


def check_page_captures(root):
    # Synthetic pages only: a cookie layer over a photo, a suggestion list over a
    # draft, lazy and loader-driven thumbnails, error pages and a direct image URL.
    ok = partial(native_content, root, "captures")

    def refused(name, session="captures", **args):
        reply = native_exchange(root, session, name, args)[3]
        assert reply.get("isError"), str(reply)[:1500]
        return json.dumps(reply)

    def note(blocks):
        return next(json.loads(b["text"]) for b in blocks[1:] if b["type"] == "text")

    def picture(blocks):
        return png_pixels(base64.b64decode(next(b for b in blocks if b["type"] == "image")["data"]))

    def near(pixel, rgb):
        return all(abs(p - q) <= 12 for p, q in zip(pixel, rgb))

    def js(tab, script):
        return json.loads(ok("evaluate", tab=tab, script=script)[1]["text"])

    site = root / "captures"
    site.mkdir()
    blue, yellow = (40, 120, 200), (255, 204, 0)
    (site / "photo.png").write_bytes(solid_png(400, 200, blue))
    (site / "thumb.png").write_bytes(solid_png(32, 18, (90, 160, 60)))
    (site / "listing.html").write_text("""<!doctype html><title>Used CPU</title>
        <style>body{margin:0;height:3000px;font:16px sans-serif} #photo{display:block;width:200px;height:100px;margin:20px}
        #copy{position:absolute;top:200px;left:20px;width:300px;height:100px;border:0;background:#fff;color:#fff}
        #tags{position:absolute;top:215px;left:40px;width:160px;height:60px;background:#fc0}
        #consent{position:fixed;inset:0;background:rgba(0,0,0,.6)} #consent div{background:#fff;margin:40px;padding:20px}</style>
        <img id="photo" src="photo.png" alt="CPU"><textarea id="copy">Guide copy #ta</textarea>
        <div id="tags" role="listbox"><div role="option">#tag</div></div>
        <div id="consent" role="dialog" aria-label="Cookie choices"><div>We use cookies <button>Accept</button></div></div>
        <script>document.querySelector('#copy').focus();</script>""", encoding="utf-8")
    cards = "".join(f'<div class="card"><img loading="lazy" src="thumb.png?lazy{i}" alt="Lazy {i}"></div>'
                    for i in range(3))
    cards += "".join(f'<div class="card"><img data-src="thumb.png?script{i}" alt="Scripted {i}"></div>'
                     for i in range(2))
    cards += '<div class="card"><img src="missing.png" alt="Gone"></div><div class="card">No picture</div>'
    (site / "shorts.html").write_text(f"""<!doctype html><title>Shorts</title>
        <style>body{{margin:0}} .card{{height:220px;margin-top:6000px}} img{{width:160px;height:90px}}</style>
        {cards}<script>
        const seen = new IntersectionObserver(entries => {{
          for (const e of entries) if (e.isIntersecting) {{ e.target.src = e.target.dataset.src; seen.unobserve(e.target); }}
        }});
        document.querySelectorAll('img[data-src]').forEach(img => seen.observe(img));
        </script>""", encoding="utf-8")
    (site / "error.html").write_text("<title>Error Page</title><img src='photo.png'>", encoding="utf-8")

    with serve(partial(SimpleHTTPRequestHandler, directory=site)) as origin:
        tab = json.loads(ok("open", url=f"{origin}/listing.html")[0]["text"])["tab"]
        # The cookie layer covers the photo: no capture of the overlay, the layer is named.
        blocked = refused("capture", tab=tab, selector="#photo")
        assert "Cookie choices" in blocked and "#consent" in blocked, blocked
        shot = ok("capture", tab=tab, selector="#photo", hide="#consent")
        width, height, pixels = picture(shot)
        assert sum(near(p, blue) for p in pixels) > len(pixels) * .9, (width, height)
        assert note(shot)["hidden"][0]["role"] == "dialog", shot
        # The suggestion list sits over the draft. It shows without hide_popups only.
        with_list = picture(ok("capture", tab=tab, selector="#copy", hide="#consent"))[2]
        assert sum(near(p, yellow) for p in with_list) > 1000
        # An agent typing the draft leaves the field focused.
        ok("evaluate", tab=tab, script="document.querySelector('#copy').focus(); true")
        state = ("[document.activeElement.localName, document.querySelector('#copy').value, "
                 "...['#consent', '#tags'].map(s => document.querySelector(s).getAttribute('style'))]")
        before = js(tab, state)
        assert before[1:] == ["Guide copy #ta", None, None], before
        clean = ok("capture", tab=tab, selector="#copy", hide="#consent", hide_popups=True)
        assert not any(near(p, yellow) for p in picture(clean)[2])
        assert {h["role"] for h in note(clean)["hidden"]} == {"dialog", "listbox"}, clean
        after = js(tab, state)
        assert after == before, (before, after)
        # Another session's capture may not hide anything in this tab.
        assert "opened by this session" in refused("capture", session="other", tab=tab, hide_popups=True)
        print("Captures named the cookie layer and hid popups for one frame without changing focus or text",
              flush=True)

        # Lazy images load in place everywhere. Loader-driven ones need scrolling,
        # which only the session that opened the tab gets, and the view comes back.
        shorts = json.loads(ok("open", url=f"{origin}/shorts.html")[0]["text"])["tab"]
        ok("evaluate", tab=shorts, script="scrollTo(0, 120); true")
        assert "opened by this session" in refused("images", session="other", tab=shorts, selector=".card")
        other = json.loads(ok("images", tab=shorts, selector=".card", scroll=False)[1]["text"])
        assert [r["i"] for r in other["loaded"]] == [0, 1, 2], other
        assert [(r["i"], r["reason"]) for r in other["missing"]] == [
            (3, "no source"), (4, "no source"), (5, "failed"), (6, "no image")], other
        assert other["started_lazy"] == 3 and other["scroll_status"] == "disabled", other
        assert "scroll=false" in other["not_scrolled"] and "interrupted_by" not in other, other
        assert js(shorts, "scrollY") == 120
        own = json.loads(ok("images", tab=shorts, selector=".card", timeout=20000)[1]["text"])
        assert [r["i"] for r in own["loaded"]] == [0, 1, 2, 3, 4], own
        assert [(r["i"], r["reason"]) for r in own["missing"]] == [(5, "failed"), (6, "no image")], own
        assert own["scrolled_and_restored"] and own["scroll_status"] == "restored", own
        assert js(shorts, "scrollY") == 120, own
        print("Image pass loaded lazy and loader-driven thumbnails, reported missing ones and restored the view",
              flush=True)

        # Error pages are named instead of captured.
        ok("go", tab=shorts, url=f"{origin}/error.html")
        assert "error_title" in refused("capture", tab=shorts, selector="img")
        ok("go", tab=shorts, url=f"{origin}/nothing.html")
        missing = refused("capture", tab=shorts, selector="body")
        assert "http_status" in missing and "404" in missing, missing
        page = ok("capture", tab=shorts)
        assert note(page)["page"]["http_status"] == 404, page
        # A public image URL is inspected directly in a temporary tab that is closed again.
        before = [t["tab"] for t in json.loads(ok("tabs", mine=True)[0]["text"])["tabs"]]
        direct = ok("image", url=f"{origin}/photo.png", max_size=100)
        info = json.loads(direct[0]["text"])
        assert info["type"] == "image/png" and (info["width"], info["height"]) == (400, 200), info
        assert info["http_status"] == 200 and "tab_left_open" not in info, info
        direct_png = base64.b64decode(next(b for b in direct if b["type"] == "image")["data"])
        width, height, pixels = picture(direct)
        assert info["capture"] == {"width": 100, "height": 50, "scale": .25}, info
        # CDP clips in CSS pixels but returns a PNG in device pixels.
        ratio = js(tab, "window.devicePixelRatio")
        assert (width, height) != (400, 200), "Direct image was returned unscaled"
        assert abs(width - 100 * ratio) <= .5 and abs(height - 50 * ratio) <= .5, (width, height, ratio, info)
        share = sum(near(p, blue) for p in pixels) / len(pixels)
        if share <= .9:
            out_path = Path("previews") / "failed-direct-image.png"
            out_path.parent.mkdir(parents=True, exist_ok=True)
            out_path.write_bytes(direct_png)
            raise AssertionError(("blue share of the direct image", share, width, height, info, str(out_path)))
        assert "HTTP 404" in refused("image", url=f"{origin}/nothing.png")
        assert [t["tab"] for t in json.loads(ok("tabs", mine=True)[0]["text"])["tabs"]] == before
        print("Failed pages were reported and a direct image URL was inspected in a closed private tab",
              flush=True)
        for opened in (tab, shorts):
            ok("close_tab", tab=opened)


def check_fill_and_visitor(root):
    # Synthetic pages only: a hidden copy of a search field ahead of the visible one,
    # a debounced result list, and a start page that reaches a consent page through
    # a page redirect and two HTTP redirects, which the default profile skips.
    ok = partial(native_content, root, "visitor")

    # Valid checksum, deliberately nonexistent all-zero bank and account.
    # Chromium tries to offer to save an IBAN after the post, even when the
    # server responds successfully. Alloy has no Chrome window for that prompt.
    iban = "DE36000000000000000000"
    bank_form = """<!doctype html><title>Bank details</title>
        <form method="post" action="/bank">
          <label>IBAN <input name="iban" id="iban"></label>
          <label>BIC <input name="bic"></label>
          <label>Account holder <input name="holder"></label>
          <button type="submit">Confirm</button>
        </form>"""

    def values(tab):
        return json.loads(ok("evaluate", tab=tab, script="[...document.querySelectorAll('#q')].map(f => f.value)")[1]["text"])

    search = """<!doctype html><title>Search</title>
        <div hidden><input id="q" aria-label="Search playlists"></div>
        <input id="q" aria-label="Search playlists"><ul id="results"></ul>
        <main id="terms">First month free. Then $49 per month.</main>
        <order-panel>Annual plan</order-panel>
        <iframe title="Delivery" srcdoc="<p>Return by Friday</p>"></iframe>
        <script>
        const panel = document.querySelector('order-panel');
        panel.style.display='block';
        panel.attachShadow({mode:'open'}).innerHTML = '<button>Track order</button><slot></slot>Then $49';
        const names = ['Alpha one', 'Alpha two', 'Beta'];
        let timer;
        document.querySelectorAll('#q')[1].addEventListener('input', event => {
          clearTimeout(timer);
          timer = setTimeout(() => {
            const query = event.target.value.toLowerCase();
            document.querySelector('#results').innerHTML = names.filter(n => n.toLowerCase().includes(query))
              .map(n => '<li class="result">' + n + '</li>').join('');
          }, 300);
        });
        </script>"""
    consent = """<!doctype html><title>Before you continue</title>
        <div id="consent" role="dialog" aria-label="Before you continue">Cookies <button>Accept all</button></div>
        <a id="signin" href="/login">Sign in</a><main></main>
        <script>
        fetch('/shelves').then(r => r.json()).then(names => {
          document.querySelector('main').innerHTML = names.map(n => '<section class="shelf">' + n + '</section>').join('');
        });
        </script>"""
    home = "<!doctype html><title>Home</title><img id='avatar' alt='Account'><section class='shelf'>Only</section>"

    class Site(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            path = self.path.split("?")[0]
            accepted = "SOCS=1" in (self.headers.get("Cookie") or "")
            if path == "/accept":
                self.reply(200, "<title>Accepted</title>", [("Set-Cookie", "SOCS=1; Path=/")])
            elif path == "/start":
                # The script starts a second same-host navigation. Serve the
                # first document after the smoke profile's 350 ms interval.
                time.sleep(.5)
                self.reply(200, "<title>Start</title><script>location.replace('/home?from=start&token=secret')</script>")
            elif path == "/home" and accepted:
                self.reply(200, home)
            elif path == "/home":
                self.reply(302, "", [("Location", "/intl/de/home?gl=DE&token=secret")])
            elif path == "/intl/de/home":
                self.reply(303, "", [("Location", "/consent?continue=%2Fhome%3Ftoken%3Dsecret")])
            elif path == "/consent":
                self.reply(200, consent)
            elif path == "/shelves":
                time.sleep(.4)
                self.reply(200, json.dumps(["Popular", "Recent", "Playlists"]), [], "application/json")
            elif path == "/search":
                self.reply(200, search)
            elif path == "/bank":
                self.reply(200, bank_form)
            elif path == "/blank":
                self.reply(200, "<!doctype html><title>Blank</title><body></body>")
            else:
                self.reply(404, "<title>Missing</title>")

        def do_POST(self):
            body = self.rfile.read(int(self.headers["Content-Length"]))
            if self.path == "/bank" and body == f"iban={iban}&bic=&holder=".encode():
                self.reply(200, "<!doctype html><title>Received</title><p id='received'>Accepted</p>")
            else:
                self.reply(400, "<title>Unexpected submission</title>")

        def reply(self, status, body, headers=(), kind="text/html; charset=utf-8"):
            data = body.encode()
            self.send_response(status)
            for key, value in [("Content-Type", kind), ("Content-Length", str(len(data))),
                               ("Cache-Control", "no-store"), *headers]:
                self.send_header(key, value)
            self.end_headers()
            self.wfile.write(data)

    with serve(Site) as origin:
        # The selector finds the hidden copy first. The visible field takes the text
        # and the debounced list is counted once it holds still.
        tab = json.loads(ok("open", url=f"{origin}/search")[0]["text"])["tab"]
        filled = ok("fill", tab=tab, selector="#q", text="alpha", snapshot=False, verify=True,
                    ready={"count": ".result", "stable_ms": 1500}, timeout=15000)
        answer = json.loads(filled[1]["text"])
        assert answer["retargeted"]["from"]["state"] == "hidden", answer
        assert answer["verification"] == "matched" and "alpha" not in str(answer), answer
        assert answer["ready"]["count"] == 2, answer
        assert values(tab) == ["", "alpha"], values(tab)
        # Inspect real Chromium tree boundaries and a same-length edit between reads.
        listing = json.loads(ok("snapshot", tab=tab)[1]["text"])["view"]
        def scope(marker):
            return next(re.match(r"\[([^\]]+)\]", row).group(1)
                        for row in listing.splitlines() if row.startswith("[") and marker in row)
        widget = scope("open-shadow")
        delivery = scope("same-origin-frame")
        assert "Track order" in json.loads(ok("snapshot", tab=tab, within=widget)[1]["text"])["view"]
        terms = json.loads(ok("read", tab=tab, within=widget, view="sections")[1]["text"])["text"]
        assert terms.splitlines() == ["Track order", "Annual plan", "Then $49"], terms
        assert "Return by Friday" in json.loads(ok("read", tab=tab, within=delivery)[1]["text"])["text"]
        part = json.loads(ok("read", tab=tab, selector="#terms", limit=8)[1]["text"])
        ok("evaluate", tab=tab, script="document.querySelector('#terms').innerText='First month free. Then $99 per month.'")
        changed = json.loads(ok("read", tab=tab, selector="#terms", revision=part["revision"],
                                offset=part["next"])[1]["text"])
        assert changed.get("changed") and changed.get("restart") == 0 and "text" not in changed, changed
        print("Scoped shadow, frame, field verification and changed-read checks passed", flush=True)
        # Refuse before inspecting or describing another session's field.
        refusal = native_exchange(root, "other", "fill", {
            "tab": tab, "selector": "#q", "text": "beta", "snapshot": False,
        })[3]
        assert refusal.get("isError") and refusal["content"][0]["text"] == "Use a tab opened by this session", refusal
        assert values(tab) == ["", "alpha"], values(tab)
        ok("close_tab", tab=tab)
        # The password form script, against real forms in frames of a page.
        source, checks = (Path(__file__).parent.joinpath(name).read_text(encoding="utf-8")
                          for name in ["../src/autofill/page.js", "smoke-autofill.js"])
        checks = re.sub(r"^//.*\n", "", checks, flags=re.M).strip()
        tab = json.loads(ok("open", url=f"{origin}/blank")[0]["text"])["tab"]
        wrong = json.loads(ok("evaluate", tab=tab, script=f"({checks})({json.dumps(source)}, '/blank')")[1]["text"])
        assert wrong == [], "\n".join(wrong)
        # Page processes start another program on macOS, which has to bring the page scripts too.
        loaded = json.loads(ok("evaluate", tab=tab, script="typeof __tachyonNotifyEvent === 'function'")[1]["text"])
        assert loaded is True, "Tachyon's page scripts did not load"
        ok("close_tab", tab=tab)
        print("Password forms were captured, filled and left alone as expected", flush=True)
        print("Fill used the visible field behind a hidden copy and counted the settled results", flush=True)

        for private in (False, True):
            print(f"Submitting a synthetic IBAN (private={private})", flush=True)
            tab = json.loads(ok("open", url=f"{origin}/bank", private=private)[0]["text"])["tab"]
            ok("fill", tab=tab, selector="#iban", text=iban, verify=True, snapshot=False)
            ok("click", tab=tab, selector="button", snapshot=False, ready={"selector": "#received"})
            result = ok("evaluate", tab=tab, script="document.querySelector('#received').textContent")
            assert json.loads(result[1]["text"]) == "Accepted", result
            ok("close_tab", tab=tab)
        print("IBAN forms submitted in regular and private tabs", flush=True)

        # The default profile has accepted cookies. A visitor still reaches consent.
        ok("check", url=f"{origin}/accept")
        assert json.loads(ok("check", url=f"{origin}/home")[1]["text"])["title"] == "Home"
        before = [t["tab"] for t in json.loads(ok("tabs", mine=True)[0]["text"])["tabs"]]
        try:
            visit = ok("check", url=f"{origin}/start?ref=secret", visitor=True, sections=".shelf",
                       consent="#consent", signed_in="#avatar", signed_out="#signin", timeout=20000)
        except Exception as err:
            if "ERR_NO_BUFFER_SPACE" in str(err) or "-176" in str(err):
                log_network_socket_diagnostics()
            raise
        meta, page = json.loads(visit[0]["text"]), json.loads(visit[1]["text"])
        if not page.get("visitor", {}).get("settled") and (
            "ERR_NO_BUFFER_SPACE" in json.dumps(page) or "-176" in json.dumps(page)
        ):
            log_network_socket_diagnostics()
        assert "secret" not in json.dumps(visit), visit
        assert meta["closed"] is True and meta["private"] is True, meta
        visitor = page["visitor"]
        hops = visitor["redirects"]
        assert [hop["url"] for hop in hops] == [
            f"{origin}/start", f"{origin}/home", f"{origin}/intl/de/home", f"{origin}/consent"], hops
        assert [(hop.get("status"), hop.get("via"), hop.get("reason")) for hop in hops] == [
            (None, None, None), (None, "page", None), (302, None, "region"), (303, None, "consent")], hops
        assert visitor["signed_out"] is True and visitor["account"] == "signed_out_marker", visitor
        assert visitor["sections"] == 3 and visitor["consent"] is True and visitor["settled"] is True, visitor
        assert page["url"] == f"{origin}/consent" and page["title"] == "Before you continue", page
        assert [t["tab"] for t in json.loads(ok("tabs", mine=True)[0]["text"])["tabs"]] == before
        print("Visitor check reported a clean signed-out visit, its redirect reasons and settled sections",
              flush=True)


# 16x16 0.3s H.264 Baseline + AAC LC MP4 clip for verifying proprietary codec demuxing and decode.
H264_AAC_MP4_B64 = (
    "AAAAIGZ0eXBpc29tAAACAGlzb21pc28yYXZjMW1wNDEAAAXMbW9vdgAAAGxtdmhkAAAAAAAAAAAAAAAAAAAD6AAAASwAAQAA"
    "AQAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
    "AAAAAwAAAmF0cmFrAAAAXHRraGQAAAADAAAAAAAAAAAAAAABAAAAAAAAASwAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAA"
    "AAAAAAABAAAAAAAAAAAAAAAAAABAAAAAABAAAAAQAAAAAAAkZWR0cwAAABxlbHN0AAAAAAAAAAEAAAEsAAAAAAABAAAAAAHZ"
    "bWRpYQAAACBtZGhkAAAAAAAAAAAAAAAAAAAoAAAADABVxAAAAAAALWhkbHIAAAAAAAAAAHZpZGUAAAAAAAAAAAAAAABWaWRl"
    "b0hhbmRsZXIAAAABhG1pbmYAAAAUdm1oZAAAAAEAAAAAAAAAAAAAACRkaW5mAAAAHGRyZWYAAAAAAAAAAQAAAAx1cmwgAAAA"
    "AQAAAURzdGJsAAAAuHN0c2QAAAAAAAAAAQAAAKhhdmMxAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAAAABAAEABIAAAASAAAAAAA"
    "AAABFUxhdmM2Mi4yOC4xMDEgbGlieDI2NAAAAAAAAAAAAAAAGP//AAAALmF2Y0MBQsAe/+EAFmdCwB7ZHsBEAAADAAQAAAMA"
    "UDxYuSABAAVoy4PLIAAAABBwYXNwAAAAAQAAAAEAAAAUYnRydAAAAAAAAEXlAAAAAAAAABhzdHRzAAAAAAAAAAEAAAADAAAE"
    "AAAAABRzdHNzAAAAAAAAAAEAAAABAAAAHHN0c2MAAAAAAAAAAQAAAAEAAAABAAAAAQAAACBzdHN6AAAAAAAAAAAAAAADAAAC"
    "jAAAAAkAAAAKAAAAHHN0Y28AAAAAAAAAAwAABpUAAArAAAAMIgAAApV0cmFrAAAAXHRraGQAAAADAAAAAAAAAAAAAAACAAAA"
    "AAAAASwAAAAAAAAAAAAAAAEBAAAAAAEAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAAAAkZWR0"
    "cwAAABxlbHN0AAAAAAAAAAEAAAEsAAAEAAABAAAAAAINbWRpYQAAACBtZGhkAAAAAAAAAAAAAAAAAACsRAAAN65VxAAAAAAA"
    "LWhkbHIAAAAAAAAAAHNvdW4AAAAAAAAAAAAAAABTb3VuZEhhbmRsZXIAAAABuG1pbmYAAAAQc21oZAAAAAAAAAAAAAAAJGRp"
    "bmYAAAAcZHJlZgAAAAAAAAABAAAADHVybCAAAAABAAABfHN0YmwAAAB+c3RzZAAAAAAAAAABAAAAbm1wNGEAAAAAAAAAAQAA"
    "AAAAAAAAAAEAEAAAAACsRAAAAAAANmVzZHMAAAAAA4CAgCUAAgAEgICAF0AVAAAAAAB9AAAAfDwFgICABRIIVuUABoCAgAEC"
    "AAAAFGJ0cnQAAAAAAAB9AAAAfDwAAAAgc3R0cwAAAAAAAAACAAAADQAABAAAAAABAAADrgAAADRzdHNjAAAAAAAAAAMAAAAB"
    "AAAAAQAAAAEAAAACAAAABQAAAAEAAAADAAAABAAAAAEAAABMc3RzegAAAAAAAAAAAAAADgAAAJkAAACiAAAAPAAAAD4AAABB"
    "AAAAQgAAAF0AAABdAAAASwAAAFQAAABcAAAAcQAAAFcAAABQAAAAIHN0Y28AAAAAAAAABAAABfwAAAkhAAAKyQAADCwAAAAa"
    "c2dwZAEAAAByb2xsAAAAAgAAAAH//wAAABxzYmdwAAAAAHJvbGwAAAABAAAADgAAAAEAAABidWR0YQAAAFptZXRhAAAAAAAA"
    "ACFoZGxyAAAAAAAAAABtZGlyYXBwbAAAAAAAAAAAAAAAAC1pbHN0AAAAJal0b28AAAAdZGF0YQAAAAEAAAAATGF2ZjYyLjEy"
    "LjEwMQAAAAhmcmVlAAAHrG1kYXTeAgBMYXZjNjIuMjguMTAxAAJgpVSQ2nIy88ennjVecuWq6yRHlJIvzCQbdwPwXqvYu+4b"
    "LalpH+PS83ver8ngbUxVY2zWmvPrJSaaqmK5iqMmlLJSyWmlJoyUKUZKMlEmtDaG0MDGzYMDIkQMbNmzaJEilNmzcUUUUUUU"
    "UUUUUUUUSIooooookREREhEUURFFEiKKIoooouAAAAJxBgX//23cRem95tlIt5Ys2CDZI+7veDI2NCAtIGNvcmUgMTY1IHIz"
    "MjIzIDA0ODBjYjAgLSBILjI2NC9NUEVHLTQgQVZDIGNvZGVjIC0gQ29weWxlZnQgMjAwMy0yMDI1IC0gaHR0cDovL3d3dy52"
    "aWRlb2xhbi5vcmcveDI2NC5odG1sIC0gb3B0aW9uczogY2FiYWM9MCByZWY9MyBkZWJsb2NrPTE6MDowIGFuYWx5c2U9MHgx"
    "OjB4MTExIG1lPWhleCBzdWJtZT03IHBzeT0xIHBzeV9yZD0xLjAwOjAuMDAgbWl4ZWRfcmVmPTEgbWVfcmFuZ2U9MTYgY2hy"
    "b21hX21lPTEgdHJlbGxpcz0xIDh4OGRjdD0wIGNxbT0wIGRlYWR6b25lPTIxLDExIGZhc3RfcHNraXA9MSBjaHJvbWFfcXBf"
    "b2Zmc2V0PS0yIHRocmVhZHM9MSBsb29rYWhlYWRfdGhyZWFkcz0xIHNsaWNlZF90aHJlYWRzPTAgbnI9MCBkZWNpbWF0ZT0x"
    "IGludGVybGFjZWQ9MCBibHVyYXlfY29tcGF0PTAgY29uc3RyYWluZWRfaW50cmE9MCBiZnJhbWVzPTAgd2VpZ2h0cD0wIGtl"
    "eWludD0yNTAga2V5aW50X21pbj0xMCBzY2VuZWN1dD00MCBpbnRyYV9yZWZyZXNoPTAgcmNfbG9va2FoZWFkPTQwIHJjPWNy"
    "ZiBtYnRyZWU9MSBjcmY9MjMuMCBxY29tcD0wLjYwIHFwbWluPTAgcXBtYXg9NjkgcXBzdGVwPTQgaXBfcmF0aW89MS40MCBh"
    "cT0xOjEuMDAAgAAAABNliIQP8RigAC0jHAAFXKOAAIYOATiU2sldlFOrKdWS6c/z7cabPGr/+tfv1xrjV6//teP588a41ev/"
    "4vf+fPGutasN/rY0fRQYC6BMsIWfqdZvKY25wGc4DAzuEzAwM7hISDAzuEhIMDAzu4SErBgYGd3CQk5CbCXf4Qqw3U+cuV6U"
    "relCb2ZuUJKkswaUJCSV4GlCQklecGNmwkJKg2bgwMbCQkqxy8Q1FFFBqKKKKNxtdFHAATryixrXjnv9n7+3xbpppeqlyOOS"
    "SSIkDuf3zpuzZjZ/chk+DDP7gZPgwz+8I+PgDP7gcPgDP7gZPgDgAQgyieKdayvn/+z/H/r/7XfF3qr317/W/H327cupVF5r"
    "YoXQjAiooNRRQagULoNaNhLMSzTM65vzU+Dt+ZwBCDKKIn1Ah0jK9f/37//X8XONcZPO68fFePjbuFaykywnnUc6innVPPOe"
    "dQnnPVlKpvpce6qfleAc8XiYpgoVcAEKMooCjQiHVqr3//tfn/1/8l8alydevX3fP427PDJeKupg+UUS3zGiiiiiiiiq4oJE"
    "RUqvWJS/oU0pkL0O2YBfgAAAAAVBmjgd6gEGMpTjXRiHREHQiFVev/6b/1/2l8XNZ1m+/v3v2ndw8JJTALq6MOfwcHp16/y1"
    "ym1zzzfSixlzD1VLPYdotXf2/0llgLWiN7cjDTreDXYybrcSccQiAySN2RrUcAEMMos6IQ6Ig6ERaMev/6Xf/t/7Xq9SWo1P"
    "0/fI628u8qJQ+n0+kibi+n0+n0o+n0+lA1wc/nA23Ase4ZAxDw3hQDbDE83KdLOkPdFjFFoCVpjvnNSzgXvrTVrFwAEAMpzo"
    "gV6EQ6lmd//3e/+//W5xNXqt8fx+/OdN08tCpMvAiYmGk7D0MbAYePHlzLwzSCL4ZztGlttYmvqLNR1hKbB/BKAqDGQ2jgEK"
    "MpCWNDirRCHRCHRCHSDf/0n+/1HUuSHr41+387de6qSVRABgYG7xlOwMfiW4/AGJXgYkDZjnJV+b3Qg5pQKU00viTLwlC/XA"
    "YlaCs7A/m3QXrwAAAAZBmlQG+oABBDKQljJQn0Ih0Ih0Ij0rdc/2/T/29petdLPGfDvrHhUzPOXJkoA0svvLeQwy0F5/RCKK"
    "KIohEiJXGGKRERS5TkfLc2FEvwd8CQUmKjo4UtiRSYuT4V8y8IW4uAEGMpCWMkijQiHQiTQiPQkFVb/47/9pd61NZo/P63+3"
    "77dyi8pMlgJu3fbp9cy5QGySGvPPPPJeeeT5rSlt64zRJKxnjXIR+GyfWp9LjhOEfLYSx0YMMc8ZxQ7pNs29LXexafBOHCvV"
    "FOWEqwg71BDvASAyixoRDohDoRFoRDoyn/9n9v/X/e5qXJctJLpyZK1dXUXgi7nnnSLqni/b2vp6kRPX0dU8WllFE1RJXROM"
    "U91CqotKaI3ySDI4cEBRUJqlBGzRWUeAAVIyixpyDoiDokzfe/rjVzVyXJJLkcMkie1rsOb13POaOdkXyno+j3LLOvc85FzN"
    "Uc7IuZVHO9FNPRueRlnao53IuZUUyqIHkTMimnXA8jg="
)


def check_proprietary_codecs(root, request):

    site = root / "codecs"
    site.mkdir(exist_ok=True)
    (site / "h264-aac.mp4").write_bytes(base64.b64decode(H264_AAC_MP4_B64))
    (site / "codecs.html").write_text("""<!doctype html><title>Codec check</title>
        <video muted playsinline></video>
        <script>
        window.probeCodecs = async () => {
          const v = document.querySelector('video');
          const out = {
            canH264: v.canPlayType('video/mp4; codecs="avc1.42E01E"'),
            canH264Aac: v.canPlayType('video/mp4; codecs="avc1.42E01E, mp4a.40.2"'),
            canAac: v.canPlayType('audio/mp4; codecs="mp4a.40.2"'),
            mseH264Aac: typeof MediaSource !== 'undefined' &&
              MediaSource.isTypeSupported('video/mp4; codecs="avc1.42E01E, mp4a.40.2"'),
            mseH264High: typeof MediaSource !== 'undefined' &&
              MediaSource.isTypeSupported('video/mp4; codecs="avc1.640028"'),
          };
          await new Promise((resolve) => {
            const done = () => resolve();
            const timer = setTimeout(done, 8000);
            v.addEventListener('loadeddata', () => { clearTimeout(timer); done(); }, {once: true});
            v.addEventListener('error', () => { clearTimeout(timer); done(); }, {once: true});
            v.src = '/h264-aac.mp4';
            v.load();
          });
          if (!v.error && v.readyState >= 2) {
            try { await v.play(); } catch (err) { out.playError = String(err); }
            await new Promise((resolve) => {
              if (v.ended || v.currentTime > 0) return resolve();
              const timer = setTimeout(resolve, 4000);
              const finish = () => { clearTimeout(timer); resolve(); };
              v.addEventListener('ended', finish, {once: true});
              v.addEventListener('timeupdate', () => { if (v.currentTime > 0) finish(); });
            });
          }
          out.width = v.videoWidth;
          out.height = v.videoHeight;
          out.duration = v.duration;
          out.readyState = v.readyState;
          out.currentTime = v.currentTime;
          out.ended = v.ended;
          out.error = v.error ? {code: v.error.code, message: v.error.message} : null;
          return out;
        };
        </script>""", encoding="utf-8")

    class QuietHandler(SimpleHTTPRequestHandler):
        def log_message(self, format, *args):
            pass

    with serve(partial(QuietHandler, directory=site)) as origin:
        page = f"{origin}/codecs.html"
        tab = json.loads(request("codecs", "open", url=page)[0]["text"])["tab"]
        res = json.loads(request("codecs", "evaluate", tab=tab, script="probeCodecs()")[1]["text"])
        assert res["canH264"] == "probably", res
        assert res["canH264Aac"] == "probably", res
        assert res["canAac"] == "probably", res
        assert res["mseH264Aac"] is True and res["mseH264High"] is True, res
        assert res["error"] is None, res
        assert res["width"] == 16 and res["height"] == 16, res
        assert res["duration"] > 0 and res["readyState"] >= 2, res
        assert res["ended"] or res["currentTime"] > 0, res
        request("codecs", "close_tab", tab=tab)
        print("H.264/AAC MP4 playback and MSE codec support passed", flush=True)


def jpeg_pixels(blocks, call, tab):
    """Decode both frames in Chromium and sample their colors."""
    frames = [b["data"] for b in blocks if b["type"] == "image"]
    assert len(frames) == 2, len(frames)
    for frame in frames:
        data = base64.b64decode(frame, validate=True)
        assert data.startswith(b"\xff\xd8") and data.endswith(b"\xff\xd9")
    script = """async frames => Promise.all(frames.map(async data => {
        const image = new Image();
        image.src = 'data:image/jpeg;base64,' + data;
        await image.decode();
        const ctx = document.createElement('canvas').getContext('2d');
        ctx.drawImage(image, 0, 0, 1, 1);
        return Array.from(ctx.getImageData(0, 0, 1, 1).data);
    }))"""
    reply = call("evaluate", tab=tab, script=f"({script})({json.dumps(frames)})")
    return json.loads(reply[1]["text"])


def check_video(root, user_page):
    # A synthetic local site only: it records its own short clip and, like a video site's
    # autoplay, opens the next video when one ends.
    call = partial(native_content, root, "video")

    def js(tab, script):
        return json.loads(call("evaluate", tab=tab, script=script)[1]["text"])

    def listed(tab):
        return next(t for t in json.loads(call("tabs", mine=True)[0]["text"])["tabs"] if t["tab"] == tab)

    site = root / "video"
    site.mkdir()
    (site / "video.html").write_text("""<!doctype html><title>Video 1</title>
        <video muted playsinline width="320" height="180"></video>
        <script>
        const v = document.querySelector('video');
        window.endedSeen = 0;
        window.record = async () => {
          const canvas = Object.assign(document.createElement('canvas'), {width: 160, height: 90});
          const g = canvas.getContext('2d');
          const recorder = new MediaRecorder(canvas.captureStream(30), {mimeType: 'video/webm;codecs=vp8'});
          const chunks = [];
          recorder.ondataavailable = e => chunks.push(e.data);
          const start = performance.now();
          const draw = () => {
            g.fillStyle = performance.now() - start < 850 ? 'red' : 'blue';
            g.fillRect(0, 0, 160, 90);
          };
          draw();
          const timer = setInterval(draw, 33);
          recorder.start();
          await new Promise(r => setTimeout(r, 2500));
          const stopped = new Promise(r => recorder.onstop = r);
          recorder.stop();
          await stopped;
          clearInterval(timer);
          v.src = URL.createObjectURL(new Blob(chunks, {type: 'video/webm'}));
          await new Promise(r => v.onloadedmetadata = r);
          if (!Number.isFinite(v.duration)) {
            // A recorded clip learns its duration once its end is found.
            const known = new Promise(r => v.ondurationchange = () => Number.isFinite(v.duration) && r());
            v.currentTime = 1e6;
            await known;
          }
          const sought = new Promise(r => v.onseeked = r);
          v.currentTime = 0;
          await sought;
          v.addEventListener('ended', () => {
            endedSeen++;
            history.pushState({}, '', '?v=next');
            document.title = 'Video 2';
          });
          return v.duration;
        };
        window.playToEnd = async () => {
          v.currentTime = Math.max(0, v.duration - 0.4);
          await v.play();
          await new Promise(r => setTimeout(r, 1500));
          return [location.search, document.title, endedSeen, v.paused];
        };
        </script>""", encoding="utf-8")
    with serve(partial(SimpleHTTPRequestHandler, directory=site)) as origin:
        page = f"{origin}/video.html"
        tab = json.loads(call("open", url=page, label="Video")[0]["text"])["tab"]
        js(tab, "record()")
        shot = call("watch", tab=tab, seconds=1, frames=1, audio=False, expected_url=page)
        assert any(b["type"] == "image" for b in shot), shot
        # Two history changes in one task cannot be spotted by URL polling.
        js(tab, "setTimeout(() => {const here = location.href; history.pushState({}, '', '?other'); history.replaceState({}, '', here)}, 500); true")
        reply = native_exchange(root, "video", "watch", {"tab": tab, "seconds": 2, "frames": 2, "expected_url": page})[3]
        assert reply.get("isError") and not any(b["type"] == "audio" for b in reply["content"]), str(reply)[:500]
        # The page moves on during the capture. What it says about addresses does not matter.
        js(tab, "setTimeout(() => history.pushState({}, '', '?v=moved&token=secret'), 2500); true")
        reply = native_exchange(root, "video", "watch", {"tab": tab, "seconds": 6, "frames": 6, "expected_url": page})[3]
        kinds = [b["type"] for b in reply["content"]]
        assert reply.get("isError"), str(reply["content"][0])
        assert 1 <= kinds.count("image") <= 4 and "audio" not in kinds, kinds
        assert "secret" not in str(reply), reply["content"][0]
        assert "?" not in json.loads(reply["content"][0]["text"]).get("url", "")
        js(tab, "window.URL = class { constructor() { this.href = location.href; } }; true")
        reply = native_exchange(root, "video", "watch", {"tab": tab, "seconds": 1, "expected_url": page + "?v=other"})[3]
        assert reply.get("isError"), str(reply)[:1500]
        assert not any(b["type"] in ("image", "audio") for b in reply["content"])
        call("close_tab", tab=tab)

        tab = json.loads(call("open", url=page, label="Video")[0]["text"])["tab"]
        guard = "Symbol.for('tachyon.ended.v1') in window"
        assert js(tab, guard) is True
        assert user_page(guard) == "false", "The user's tab got the agent autoplay guard"
        duration = js(tab, "record()")
        assert 1.5 < duration < 4, duration
        blocks = call("video_frames", tab=tab, times=[0.5, 1.2, duration + 1], frame_timeout_ms=3000)
        report = json.loads(blocks[1]["text"])
        frames = report["frames"]
        assert abs(frames[0]["actual"] - 0.5) <= .1 and abs(frames[1]["actual"] - 1.2) <= .1, report
        assert frames[2]["missing"] == "outside duration" and len(report["missing"]) == 1, report
        assert "resume" not in report and report["restored_time"] == 0, report
        red, blue = jpeg_pixels(blocks, call, tab)
        assert red[0] > 200 and red[2] < 50 and blue[2] > 200 and blue[0] < 50, (red, blue)
        assert js(tab, "[v.paused, v.currentTime]") == [True, 0]
        print("Video frames came one at a time with actual timestamps and the player put back", flush=True)

        # A site that starts its player again after every seek.
        js(tab, "window.restarts = true; v.loop = true; v.addEventListener('seeked', () => restarts && v.play()); true")
        stopped = json.loads(call("video_frames", tab=tab, times=[0.5])[1]["text"])
        assert stopped["stopped"] == "playback resumed" and stopped["frames_captured"] == 0, stopped
        assert js(tab, "v.paused") and stopped.get("restored_time") == 0, stopped
        assert js(tab, "v.play().then(() => !v.paused)") is True
        # The first frame can be taken before the site starts the player again. By the second it plays.
        blocks = call("video_frames", tab=tab, times=[0.6, 1.3], allow_playback=True)
        report = json.loads(blocks[1]["text"])
        for wanted, frame in zip([0.6, 1.3], report["frames"]):
            assert "actual" in frame and abs(frame["actual"] - wanted) <= .1, report
        assert report["frames"][1]["method"] == "playback", report
        red, blue = jpeg_pixels(blocks, call, tab)
        assert red[0] > 200 and red[2] < 50 and blue[2] > 200 and blue[0] < 50, (red, blue)
        assert report["playing"] is True and js(tab, "v.paused") is False, report
        # Paused before the call, so paused again at its place, although the site restarts it.
        js(tab, """(async () => {
            restarts = false;
            v.pause();
            await new Promise(r => { v.addEventListener('seeked', r, {once: true}); v.currentTime = 0.2; });
            restarts = true;
            return true;
        })()""")
        report = json.loads(call("video_frames", tab=tab, times=[0.7], allow_playback=True)[1]["text"])
        assert report["frames_captured"] == 1 and report["playing"] is False, report
        paused, place = js(tab, "[v.paused, v.currentTime]")
        assert paused and abs(place - 0.2) <= .1, (paused, place, report)
        assert js(tab, "typeof window.__tachyonInteraction === 'undefined'") is True
        assert js(tab, "typeof window[Symbol.for('tachyon.video.capture')] === 'undefined'") is True
        call("close_tab", tab=tab)
        print("Paused capture stopped on playback and released the guard", flush=True)

        tab = json.loads(call("open", url=page, label="Video")[0]["text"])["tab"]
        duration = js(tab, "record()")

        assert js(tab, "playToEnd()") == ["", "Video 1", 0, True]
        place = json.loads(call("park", tab=tab)[1]["text"])
        assert place["url"] == page and abs(place["time"] - duration) < .1 and not place["blank"], place
        assert listed(tab)["parked"]["url"] == page
        # The same site does move on once the guard is gone, as in a tab the user interacted with.
        js(tab, "window[Symbol.for('tachyon.ended.v1')].off(); true")
        assert js(tab, "playToEnd()") == ["?v=next", "Video 2", 1, True]
        call("park", tab=tab, blank=True)
        until = time.monotonic() + 10
        while (row := listed(tab))["url"] != "about:blank" and time.monotonic() < until:
            time.sleep(.2)
        assert row["url"] == "about:blank" and row["parked"]["url"] == page + "?v=next", row
        call("close_tab", tab=tab)
        print("An ended video kept the agent tab in place, and park recorded and blanked it", flush=True)


def check_notifications(executable, root, benchmark=False):
    """Site notifications in a real build: the page API, an allowed site's notification, the
    question in the user's tab, quiet agent tabs, refused push messages, and allowed sites kept
    running in the background. With benchmark, measures what keeping one running costs."""

    chat = """<!doctype html><title>Chat</title><ul id="log"></ul><script>
        window.messages = 0;
        window.sawApi = typeof Notification + ' ' + typeof Notification?.requestPermission;
        const log = document.querySelector('#log');
        const events = new EventSource('/events');
        events.onmessage = e => {
          const row = document.createElement('li');
          row.textContent = 'Message ' + (++window.messages) + ' ' + e.data;
          log.prepend(row);
          while (log.children.length > 200) log.lastChild.remove();
          document.title = '(' + window.messages + ') Chat';
        };
        </script>"""

    class Site(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            if self.path == "/events":
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("Cache-Control", "no-store")
                self.end_headers()
                try:
                    for i in range(100000):
                        self.wfile.write(f"data: {i} {'x' * 200}\n\n".encode())
                        self.wfile.flush()
                        time.sleep(1)
                except OSError:
                    return
                return
            body = (chat if self.path.startswith("/chat") else
                    "<!doctype html><title>Ask</title><script>window.messages = 0;</script>")
            if self.path == "/sw.js":
                body, kind = "self.addEventListener('install', () => self.skipWaiting());", "text/javascript"
            else:
                kind = "text/html"
            data = body.encode()
            self.send_response(200)
            self.send_header("Content-Type", kind)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)


    def launch(data, keep_running):
        data.mkdir(parents=True, exist_ok=True)
        (data / "config.toml").write_text(
            "mcp_port = 0\ncdp_port = 0\nsuspend_after_secs = 5\nunload_after_mins = 1\n"
            f"discard_grace_mins = 0\nnotify_in_background = {str(keep_running).lower()}\n"
            f"log_level = \"{'trace' if benchmark else 'debug'}\"\nreduced_motion_sites = [\"{asking}\"]\n"
            # A runner's Windows may prefer less motion everywhere.
            'extra_browser_args = "--force-prefers-no-reduced-motion"\n', encoding="utf-8")
        (data / "notifications.json").write_text(json.dumps({allowed: "allow"}), encoding="utf-8")
        tabs = [{"title": "", "url": ""}, {"title": "Chat", "url": f"{allowed}/chat.html"},
                {"title": "Ask", "url": f"{asking}/ask.html"}]
        (data / "session.json").write_text(json.dumps({"tabs": tabs, "active": 0}), encoding="utf-8")
        return subprocess.Popen([executable], cwd=executable.parent, env={**os.environ, "TACHYON_DATA": str(data)})

    def client(data, process):
        wait_for = partial(wait_for_process, process)
        wait_for("the MCP endpoint", (data / "mcp-url.txt").is_file)
        endpoint = (data / "mcp-url.txt").read_text().strip()

        def call(name, session="notify", **args):
            return http_call(endpoint, name, args, credentials_for(data, session), timeout=15)

        def tabs():
            return json.loads(call("list_tabs")[0]["text"])["tabs"]

        def tab_of(url):
            return next(t for t in tabs() if t["url"].startswith(url))

        def js(tab, script):
            until = time.monotonic() + 20
            while True:
                try:
                    return json.loads(call("execute_js", tab_id=tab, script=script)[0]["text"])
                except RuntimeError as error:
                    # A page that just opened or woke answers a moment later.
                    if "loading" not in str(error) or time.monotonic() > until:
                        raise
                    time.sleep(.3)

        return wait_for, call, tabs, tab_of, js

    def show_log(data):
        log = data / "tachyon.log"
        if log.exists():
            lines = [line for line in log.read_text(encoding="utf-8", errors="replace").splitlines()
                     if "mcp " not in line and not any(k in line.lower() for k in ["token", "cookie", "password"])]
            print("--- notification check log ---")
            for line in [line for line in lines if "notification" in line.lower() or "CDP" in line] + lines[-40:]:
                print(line)

    def stop(process):
        if process.poll() is None:
            subprocess.run(["pwsh", "-NoProfile", "-Command",
                            f"(Get-Process -Id {process.pid}).CloseMainWindow() | Out-Null"], check=False)
            try:
                process.wait(timeout=15)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()

    with serve(Site) as allowed:
        asking = allowed.replace("127.0.0.1", "localhost")
        if benchmark:
            results = {}
            for keep_running in (True, False):
                data = root / f"bench-{keep_running}"
                process = launch(data, keep_running)
                try:
                    wait_for, call, tabs, tab_of, js = client(data, process)
                    chat_tab, blank = tab_of(allowed)["tab_id"], tabs()[0]["tab_id"]
                    call("activate_tab", tab_id=chat_tab)
                    wait_for("chat messages", lambda: js(chat_tab, "window.messages || 0") >= 3)
                    call("activate_tab", tab_id=blank)
                    # Past the one-minute unload, so the other run has unloaded the chat.
                    time.sleep(75)
                    if not keep_running:
                        wait_for("chat to unload", lambda: not tab_of(allowed)["loaded"])
                    readings = partial(resource_samples, data)
                    before = len(readings())
                    wait_for("resource samples", lambda: len(readings()) >= before + 15, 60)
                    last = readings()[-15:]
                    row = tab_of(allowed)
                    results[keep_running] = (*summarize_samples(last), row)
                    print(f"notify_in_background={keep_running}: {results[keep_running][0]} MiB median, "
                          f"{results[keep_running][1]:.2f} CPU ms/s mean over 15 samples; chat tab "
                          f"loaded={row['loaded']} suspended={row['suspended']}", flush=True)
                except Exception:
                    show_log(data)
                    raise
                finally:
                    stop(process)
            (on_mb, on_cpu, on_row), (off_mb, off_cpu, off_row) = results[True], results[False]
            assert on_row["loaded"] and not on_row["suspended"], on_row
            assert not off_row["loaded"], off_row
            print(f"Keeping one chat page running in the background costs {on_mb - off_mb} MiB and "
                  f"{on_cpu - off_cpu:.2f} CPU ms/s ({(on_cpu - off_cpu) / 10:.3f} % of one core)", flush=True)
            return

        data = root / "notify"
        process = launch(data, True)
        try:
            wait_for, call, tabs, tab_of, js = client(data, process)
            chat_tab, ask_tab = tab_of(allowed)["tab_id"], tab_of(asking)["tab_id"]
            call("activate_tab", tab_id=chat_tab)
            wait_for("the chat page", lambda: js(chat_tab, "window.messages || 0") >= 1)
            # The tab's first page, restored at startup, has the API before its own scripts run.
            first = js(chat_tab, "window.sawApi")
            assert first == "function function", f"the restored chat page's script saw {first!r}"
            api = js(chat_tab, "[typeof Notification, Notification.permission, typeof PushManager, "
                               "Notification.maxActions]")
            assert api == ["function", "granted", "function", 0], api
            js(chat_tab, """window.shown = null;
                const note = new Notification('Smoke', {body: 'From the chat page', tag: 'smoke'});
                note.onshow = () => window.shown = 'show';
                note.onerror = () => window.shown = 'error';
                true""")
            shown = wait_for("the notification's answer", lambda: js(chat_tab, "window.shown"), 10)
            status = json.loads(call("browser_status")[0]["text"])
            notices = [n["text"] for n in status.get("notices", [])]
            if os.name == "nt":
                icon_file = data / "notification-icon.png"
                assert icon_file.is_file(), f"missing {icon_file}; notices={notices}"
                assert icon_file.read_bytes().startswith(b"\x89PNG\r\n\x1a\n"), (
                    "notification icon is not a PNG"
                )
            if shown == "error":
                # A runner without a desktop session may refuse toasts; the user must hear why.
                assert any("Could not show a notification" in n for n in notices), notices
            print(f"An allowed site's notification answered {shown!r}", notices, flush=True)
            # Blink adds service workers after Tachyon's script starts; the script waits for them.
            workers = js(chat_tab, "[typeof navigator.serviceWorker, "
                                   "typeof ServiceWorkerRegistration.prototype.showNotification]")
            assert workers == ["object", "function"], workers
            js(chat_tab, """window.pushed = null;
                navigator.serviceWorker.register('/sw.js')
                  .then(r => r.pushManager.subscribe({userVisibleOnly: true}))
                  .then(() => window.pushed = 'subscribed', e => window.pushed = e.name + ': ' + e.message);
                true""")
            pushed = wait_for("the push refusal", lambda: js(chat_tab, "window.pushed"), 15)
            assert pushed.startswith("AbortError") and "Google" in pushed, pushed
            notices = [n["text"] for n in json.loads(call("browser_status")[0]["text"])["notices"]]
            assert any("push messages" in n for n in notices), notices
            print("A push subscription was refused with its reason, and the user was told", flush=True)

            # An undecided site in the user's tab waits for their answer.
            before = js(chat_tab, "window.messages")
            call("activate_tab", tab_id=ask_tab)
            wait_for("the asking page", lambda: js(ask_tab, "typeof Notification") == "function")
            assert js(ask_tab, "Notification.permission") == "default"
            js(ask_tab, "window.answer = 'waiting'; Notification.requestPermission().then(a => window.answer = a); true")
            wait_for("the question", lambda: tab_of(asking)["notification_question"] == urlsplit(asking).netloc)
            time.sleep(1)
            assert js(ask_tab, "window.answer") == "waiting"
            print("An undecided site's question waits for the user over its tab", flush=True)

            # The allowed chat keeps running in the background; the other page freezes.
            def background_count():
                rows = {t["tab_id"]: t for t in tabs()}
                assert rows[ask_tab]["active"] and not rows[chat_tab]["active"], rows
                chat_row = rows[chat_tab]
                assert chat_row["loaded"] and not chat_row["suspended"], chat_row
                count = re.fullmatch(r"\((\d+)\) Chat", chat_row["title"])
                assert count, chat_row
                return int(count[1])

            time.sleep(9)
            previous = max(before, background_count())
            wait_for("background chat delivery", lambda: background_count() > previous)
            call("activate_tab", tab_id=chat_tab)
            time.sleep(9)
            assert tab_of(asking)["suspended"], tab_of(asking)
            print("The allowed site kept running in the background while the other page froze", flush=True)

            # The native toast path replies with a second show or error if it also handles this note.
            agent_tab = json.loads(call("open", url=f"{allowed}/ask.html")[0]["text"])["tab"]
            reply = call("evaluate", tab=agent_tab, script="""new Promise(done => {
                const note = new Notification('For the agent', {body: 'Quiet'});
                window.noteEvents = [];
                note.onshow = note.onerror = event => {
                    window.noteEvents.push(event.type);
                    done(event.type);
                }; })""")
            # Strings come back as they are.
            assert reply[1]["text"].strip('"') == "show", reply
            other = json.loads(call("open", url=f"{asking}/ask.html")[0]["text"])["tab"]
            asked = call("evaluate", tab=other, script="Notification.requestPermission()")
            assert asked[1]["text"].strip('"') == "default", asked
            listed = {t["tab"]: t for t in json.loads(call("tabs", mine=True)[0]["text"])["tabs"]}
            assert listed[agent_tab]["notifications"][0]["title"] == "For the agent", listed[agent_tab]
            assert listed[other]["notifications"][0]["asked"] == "notifications", listed[other]
            by_id = {row["tab_id"]: row for row in tabs()}
            for agent in (agent_tab, other):
                assert by_id[agent]["notification_question"] is None, by_id[agent]
            events = call("evaluate", tab=agent_tab, script="window.noteEvents")
            assert json.loads(events[1]["text"]) == ["show"], events
            print("Agent tabs recorded a single notification response and no user question", flush=True)

            # The choice follows the site a tab is on, not the tab.
            def reduced(tab):
                return js(tab, "matchMedia('(prefers-reduced-motion: reduce)').matches")

            assert reduced(other) and not reduced(agent_tab), (reduced(other), reduced(agent_tab))
            for site, asked in ((asking, True), (allowed, False)):
                call("go", tab=agent_tab, url=f"{site}/ask.html")
                wait_for(f"reduced motion {asked} at {site}", lambda: reduced(agent_tab) is asked, 10)
            print("Only the chosen site was asked for less motion", flush=True)
        except Exception:
            show_log(data)
            raise
        finally:
            stop(process)


def check_side_by_side(executable, root):
    """A second data folder is a second browser, not a launch handed to the first."""
    running = []
    try:
        for name in ("first", "second"):
            data = root / name
            data.mkdir()
            (data / "config.toml").write_text("mcp_port = 0\ncdp_port = 0\n", encoding="utf-8")
            process = subprocess.Popen([executable], cwd=executable.parent,
                                       env={**os.environ, "TACHYON_DATA": str(data)})
            running.append(process)
            until = time.monotonic() + 30
            while not (data / "mcp-url.txt").is_file():
                assert process.poll() is None, f"the {name} browser exited with {process.returncode}"
                assert time.monotonic() < until, f"the {name} browser opened no MCP endpoint"
                time.sleep(.2)
        time.sleep(2)
        assert all(p.poll() is None for p in running), [p.returncode for p in running]
        print("Two data folders ran two browsers side by side", flush=True)
    finally:
        for process in running:
            if process.poll() is None:
                process.kill()
                process.wait()


def install_mv3(root):
    extension = root / "extensions" / "smoke-mv3"
    extension.mkdir(parents=True)
    (extension / "manifest.json").write_text(json.dumps({
        "manifest_version": 3, "name": "Tachyon smoke", "version": "1.0",
        "permissions": ["cookies", "storage"],
        "host_permissions": ["http://127.0.0.1/*"],
        "background": {"service_worker": "worker.js"},
        "content_scripts": [{"matches": ["http://127.0.0.1/test1.html"], "js": ["content.js"]}],
    }), encoding="utf-8")
    (extension / "worker.js").write_text("""
        async function update(url) {
            const key = {url, name: "mv3"};
            const before = await chrome.cookies.get(key);
            if (!before?.httpOnly) throw new Error("Missing HttpOnly cookie");
            const {visits = 0} = await chrome.storage.local.get("visits");
            await chrome.cookies.set({...key, path: "/", httpOnly: true, value: "updated"});
            const after = await chrome.cookies.get(key);
            await chrome.storage.local.set({visits: visits + 1});
            return {before: before.value, after: after?.value, httpOnly: after?.httpOnly, visits};
        }
        chrome.runtime.onMessage.addListener((message, sender, reply) => {
            if (message !== "update") return;
            update(sender.url).then(reply, error => reply({error: String(error)}));
            return true;
        });
    """, encoding="utf-8")
    (extension / "content.js").write_text("""
        const data = document.documentElement.dataset;
        data.mv3 = "started";
        async function run() {
            const result = await chrome.runtime.sendMessage("update");
            const response = await fetch("/verify-cookie");
            data.mv3Result = JSON.stringify({...result, sent: await response.text()});
        }
        run().catch(error => { data.mv3Result = JSON.stringify({error: String(error)}); });
    """, encoding="utf-8")


def check_mv3(call, wait_for, tab, restored):
    def read(field):
        script = f"document.documentElement.dataset.{field} || ''"
        return json.loads(call("execute_js", tab_id=tab, script=script)["text"])

    wait_for("MV3 content script", lambda: read("mv3") == "started")
    result = json.loads(wait_for("MV3 service worker reply", lambda: read("mv3Result")))
    assert result == {"before": "initial", "after": "updated", "httpOnly": True,
                      "visits": int(restored), "sent": "updated"}, result
    print("Unpacked MV3 content script, worker messaging, HttpOnly cookie and storage verified",
          "after restart" if restored else "on first launch", flush=True)


def check_profiles(executable, root):
    class Site(SimpleHTTPRequestHandler):
        def end_headers(self):
            if self.path == "/test1.html":
                self.send_header("Set-Cookie", "mv3=initial; HttpOnly; Path=/")
                self.send_header("Cache-Control", "no-store")
            super().end_headers()

        def do_GET(self):
            if self.path != "/verify-cookie":
                return super().do_GET()
            cookie = SimpleCookie(self.headers.get("Cookie", "")).get("mv3")
            self.send_response(200)
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            if cookie:
                self.wfile.write(cookie.value.encode())

    install_mv3(root)
    site = root / "site"
    site.mkdir()
    with serve(partial(Site, directory=site)) as origin:
        for restored in (False, True):
            # On restart the test site still owns the preferred MCP port.
            smoke(executable, root, profile_case=(origin, restored),
                  mcp_port=urlsplit(origin).port if restored else 0)


def thread_names(pid):
    """The names a process's threads were given, or None where this cannot be read."""
    if sys.platform == "linux":
        names = []
        for p in Path(f"/proc/{pid}/task").glob("*/comm"):
            try:
                names.append(p.read_text(errors="replace").strip())
            except ProcessLookupError:
                continue  # The thread ended while we read its name.
            except FileNotFoundError:
                continue
        return names
    if sys.platform != "win32":
        return None
    import ctypes
    from ctypes import wintypes

    class Entry(ctypes.Structure):
        _fields_ = [("size", wintypes.DWORD), ("usage", wintypes.DWORD), ("thread", wintypes.DWORD),
                    ("process", wintypes.DWORD), ("base", wintypes.LONG), ("delta", wintypes.LONG),
                    ("flags", wintypes.DWORD)]

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.CreateToolhelp32Snapshot.restype = wintypes.HANDLE
    kernel.OpenThread.restype = wintypes.HANDLE
    kernel.Thread32First.argtypes = [wintypes.HANDLE, ctypes.POINTER(Entry)]
    kernel.Thread32Next.argtypes = [wintypes.HANDLE, ctypes.POINTER(Entry)]
    kernel.GetThreadDescription.argtypes = [wintypes.HANDLE, ctypes.POINTER(ctypes.c_void_p)]
    kernel.LocalFree.argtypes = [ctypes.c_void_p]
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    snapshot = kernel.CreateToolhelp32Snapshot(0x4, 0)  # every thread on the system
    names = []
    entry = Entry(size=ctypes.sizeof(Entry))
    more = kernel.Thread32First(snapshot, ctypes.byref(entry))
    while more:
        if entry.process == pid:
            handle = kernel.OpenThread(0x0800, False, entry.thread)  # query limited information
            if handle:
                text = ctypes.c_void_p()
                if kernel.GetThreadDescription(handle, ctypes.byref(text)) >= 0 and text:
                    names.append(ctypes.wstring_at(text))
                    kernel.LocalFree(text)
                kernel.CloseHandle(handle)
        more = kernel.Thread32Next(snapshot, ctypes.byref(entry))
    kernel.CloseHandle(snapshot)
    return names


def check_plugins(executable, root):
    """The example plugin in a fresh profile: its events, its command acting through MCP as
    itself, a broken plugin's notice, and that it ends when Tachyon ends without closing."""
    import shutil
    (root / "config.toml").write_text('mcp_port = 0\ncdp_port = 0\nlog_level = "debug"\n', encoding="utf-8")
    plugin = root / "plugins" / "event-log"
    shutil.copytree(Path(__file__).with_name("plugin-example"), plugin)
    log = plugin / "plugin.log"
    page = root / "plugin-page.html"
    page.write_text("<title>Plugin page</title><h1>Plugin page</h1>", encoding="utf-8")
    process = subprocess.Popen([executable], cwd=executable.parent, env={**os.environ, "TACHYON_DATA": str(root)})

    wait_for = partial(wait_for_process, process)

    def lines():
        found = []
        text = log.read_text(encoding="utf-8", errors="replace") if log.exists() else ""
        for line in text.splitlines():
            try:
                found.append(json.loads(line))
            except ValueError:
                pass  # Node's own warnings, or a line still being written
        return [line for line in found if isinstance(line, dict)]

    try:
        wait_for("the MCP endpoint", (root / "mcp-url.txt").is_file)
        endpoint = (root / "mcp-url.txt").read_text().strip()
        meta = credentials_for(root, "plugins")

        def call(name, **args):
            text = http_call(endpoint, name, args, meta)[0]["text"]
            return json.loads(text) if text.startswith(("{", "[")) else text

        listing = wait_for("the plugins to load", lambda: (l := call("plugins")) and l["plugins"] and l)
        row, = listing["plugins"]
        assert row["id"] == "event-log" and row["enabled"] and not row["running"], row
        assert row["agent_name"] == "plugin Event log" and listing["mcp"], listing
        assert row["commands"] == [{"id": "page-title", "title": "Log page title", "shortcut": "Ctrl+Shift+Y"}], row
        assert Path(listing["folder"]) == root / "plugins", listing
        print("The example plugin is listed and waits for its first event", flush=True)

        tab = next(t["tab_id"] for t in call("list_tabs")["tabs"] if t["active"])
        call("navigate", tab_id=tab, url=page.as_uri())
        loaded = wait_for("the plugin to hear the page load", lambda: next(
            (l for l in lines() if l.get("event", {}).get("type") == "page_loaded"
             and l["event"].get("url") == page.as_uri()), None))
        assert loaded["event"]["tab"] == tab and loaded["event"]["title"] in ("Plugin page", ""), loaded
        started = next(l for l in lines() if "started" in l)
        assert started["plugin"] == "event-log" and started["protocol"] == 1 and started["mcp"], started
        assert call("plugins")["plugins"][0]["running"]
        print("The plugin started on demand and heard the page load", flush=True)

        sent = call("plugins", action="run", plugin="event-log", command="page-title", tab=tab)
        assert sent["done"] == {"sent": "page-title", "plugin": "event-log", "tab": tab}, sent
        answer = wait_for("the plugin's command to read the page through MCP", lambda: next(
            (l for l in lines() if l.get("command") == "page-title"), None))
        assert answer == {"command": "page-title", "tab": tab, "title": "Plugin page"}, answer
        print("Its command read the tab through MCP with the plugin's own session", flush=True)

        def plugin_threads():
            # Chromium starts and ends threads of its own, so count only Tachyon's plugin threads.
            time.sleep(2)
            names = thread_names(process.pid)
            return None if names is None else sorted(n for n in names if n.startswith("plugin "))

        # What a running plugin costs Tachyon, and how fast a command reaches a stopped one.
        call("plugins", action="reload", plugin="event-log")
        assert not call("plugins")["plugins"][0]["running"]
        idle = plugin_threads()
        start = time.monotonic()
        call("plugins", action="run", plugin="event-log", command="page-title", tab=tab)
        first = started["started"]

        def restarted():
            current = None
            for record in lines():
                if "started" in record:
                    current = record
                elif current and current["started"] != first and record == answer:
                    return current

        started = wait_for("the restarted plugin's answer", restarted)
        answered = (time.monotonic() - start) * 1000
        running = plugin_threads()
        print(f"Plugin cost: plugin threads {idle} stopped, {running} running; first command "
              f"answered through MCP in {answered:.0f} ms including the plugin's start", flush=True)

        broken = root / "plugins" / "broken"
        broken.mkdir()
        (broken / "plugin.toml").write_text('name = "Broken"\n', encoding="utf-8")
        reloaded = call("plugins", action="reload", plugin="broken")
        assert any("Plugin broken was not loaded" in p for p in reloaded["problems"]), reloaded
        notices = call("browser_status")["notices"]
        assert any(n["topic"] == "plugin" and "broken" in n["text"] for n in notices), notices
        still = next(p for p in call("plugins")["plugins"] if p["id"] == "event-log")
        assert still["running"], still
        print("A broken plugin.toml shows the user a notice and leaves the others running", flush=True)

        pid = started["started"]
        process.kill()
        process.wait()

        def gone():
            if sys.platform == "win32":
                import csv
                result = subprocess.run(["tasklist", "/FI", f"PID eq {pid}", "/FO", "CSV", "/NH"],
                                        capture_output=True, text=True, timeout=10)
                if result.returncode:
                    raise RuntimeError(f"tasklist failed ({result.returncode}): {result.stderr or result.stdout}")
                return not any(len(row) > 1 and row[1] == str(pid) for row in csv.reader(result.stdout.splitlines()))
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                return True
            except PermissionError:
                return False
            return False

        until = time.monotonic() + 15
        while not gone():
            assert time.monotonic() < until, f"plugin process {pid} outlived Tachyon"
            time.sleep(.2)
        print("The plugin ended with Tachyon after Tachyon was killed", flush=True)
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
        if log.exists():
            print("plugin.log:", log.read_text(encoding="utf-8", errors="replace")[-2000:], flush=True)


if __name__ == "__main__":
    if os.environ.get("GITHUB_ACTIONS") != "true":
        raise SystemExit("Use the cloud build workflow to run the browser smoke check.")
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as scratch:
        agent_only = "--benchmark-agent" in sys.argv
        if agent_only and sys.platform != "win32":
            raise SystemExit("The agent benchmark requires the Windows runner.")
        defaults = "--benchmark-defaults" in sys.argv or agent_only
        executable = Path(sys.argv[1]).resolve()
        benchmark = "--benchmark" in sys.argv or defaults
        if "--benchmark-notify" in sys.argv:
            if sys.platform != "win32":
                raise SystemExit("The notification benchmark requires the Windows runner.")
            check_notifications(executable, Path(scratch), benchmark=True)
        elif benchmark:
            smoke(executable, Path(scratch), benchmark, defaults, agent_only=agent_only)
        else:
            from smoke_pacing import synthetic_proxy
            with synthetic_proxy() as proxy:
                smoke(executable, Path(scratch), proxy=proxy)
            if sys.platform == "win32":
                check_notifications(executable, Path(scratch) / "notifications")
            profiles = Path(scratch) / "profiles"
            profiles.mkdir()
            check_profiles(executable, profiles)
            plugins = Path(scratch) / "plugins-check"
            plugins.mkdir()
            check_plugins(executable, plugins)
            side_by_side = Path(scratch) / "side-by-side"
            side_by_side.mkdir()
            check_side_by_side(executable, side_by_side)
