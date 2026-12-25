"""CPU of the packaged browser on an animated page, at a 240 Hz monitor's rate and at each limit.

Chromium's --fake-vsync-rate stands in for the monitor, which the cloud runner lacks. It only works
where Chromium draws through Direct3D, so the runner draws in software through it: that counts as CPU
here and does not on a PC with a graphics card. Fails when a limit no longer slows pages down, since
Chromium may drop the switch without a word.
"""
import json
import os
import re
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from urllib.request import Request, urlopen

# A chat page at work: a spinner, a pulsing word and a message that grows 30 times a second.
PAGE = """<!doctype html><title>Frames</title><style>
.spin{width:18px;height:18px;border:3px solid #555;border-top-color:#fff;border-radius:50%;
animation:spin 1s linear infinite}.pulse{animation:pulse 1.5s ease-in-out infinite}
@keyframes spin{to{transform:rotate(360deg)}}@keyframes pulse{50%{color:#999}}
#log{height:80vh;overflow:auto}</style><div class=spin></div><div class=pulse>Working</div>
<div id=log></div><script>
const log = document.getElementById('log');
for (let i = 0; i < 300; i++) {
    const row = document.createElement('div');
    row.textContent = `Message ${i} ` + 'lorem ipsum dolor '.repeat(12);
    log.append(row);
}
let frames = 0, text = '';
const frame = () => { frames++; requestAnimationFrame(frame); };
requestAnimationFrame(frame);
setInterval(() => {
    text = text.length > 6000 ? '' : text + ' token';
    const rows = Array.from({length: 6000}, (_, i) => ({id: i, text: 'row ' + i, at: [i, i + 1]}));
    log.lastChild.textContent = text + rows.length;
    log.scrollTop = 1e9;
}, 33);
</script>"""
DIRECT3D = "--ignore-gpu-blocklist --use-angle=d3d11-warp"
CASES = {
    "240 Hz monitor": (f"--fake-vsync-rate=240 {DIRECT3D}", None),
    "limit 60": (f"--fake-vsync-rate=62.5 {DIRECT3D}", 70),
    "limit 30": (f"--fake-vsync-rate=30.303 {DIRECT3D}", 35),
}


def measure(executable, root, switches):
    page = root / "frames.html"
    page.write_text(PAGE, encoding="utf-8")
    (root / "config.toml").write_text(
        f'mcp_port = 0\ncdp_port = 0\nlog_level = "trace"\nframe_rate_limit = 0\n'
        f'extra_browser_args = "{switches}"\n', encoding="utf-8")
    (root / "session.json").write_text(json.dumps(
        {"tabs": [{"title": "", "url": page.as_uri()}], "active": 0}), encoding="utf-8")
    process = subprocess.Popen([executable], cwd=executable.parent,
                               env={**os.environ, "TACHYON_DATA": str(root)})

    def script(source):
        body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
            "name": "execute_js", "arguments": {"script": source}}}).encode()
        url = (root / "mcp-url.txt").read_text().strip()
        with urlopen(Request(url, data=body, headers={"Content-Type": "application/json"}), timeout=12) as r:
            return json.load(r)["result"]["content"][0]["text"]

    def readings():
        text = (root / "tachyon.log").read_text(encoding="utf-8", errors="replace")
        return [(float(cpu), int(mb)) for mb, cpu in
                re.findall(r"memory: browser (\d+) MB in \d+ processes, CPU ([\d.]+) ms/s", text)]

    try:
        until = time.monotonic() + 30
        while True:
            try:
                if int(script("frames")) > 0:
                    break
            except (OSError, ValueError, KeyError):
                pass
            if process.poll() is not None or time.monotonic() > until:
                raise RuntimeError(f"the page never drew (exit code {process.poll()})")
            time.sleep(.2)
        time.sleep(4)
        first, before, start = int(script("frames")), len(readings()), time.monotonic()
        while len(readings()) < before + 5:
            if time.monotonic() - start > 30:
                raise RuntimeError("no CPU samples in tachyon.log")
            time.sleep(.2)
        fps = (int(script("frames")) - first) / (time.monotonic() - start)
        # The first sample began before this measurement.
        cpu, memory = zip(*readings()[before + 1:before + 5])
        return statistics.mean(cpu), statistics.mean(memory), fps
    finally:
        process.kill()
        process.wait()


if __name__ == "__main__":
    if os.environ.get("GITHUB_ACTIONS") != "true":
        raise SystemExit("Use the cloud build workflow to run the frame benchmark.")
    late = []
    for name, (switches, most) in CASES.items():
        with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as scratch:
            cpu, memory, fps = measure(Path(sys.argv[1]).resolve(), Path(scratch), switches)
        print(f"{name}: {cpu:.0f} CPU ms/s, {memory:.0f} MB, {fps:.0f} fps", flush=True)
        if most and fps > most:
            late.append(f"{name} drew {fps:.0f} frames a second")
    if late:
        raise SystemExit("The frame rate limit does not work: " + "; ".join(late))
