"""Meter a dedicated PulseAudio null sink on the isolated Linux build runner."""
from array import array
import os
import subprocess
import tempfile
import time


class VirtualSpeaker:
    def __init__(self, request, control_tab):
        self.request = request
        self.control_tab = control_tab

    def start(self):
        if os.getenv("GITHUB_ACTIONS") != "true" or os.getenv("PULSE_SINK") != "tachyon_trial":
            raise RuntimeError("The virtual speaker is only for the cloud browser check")
        self.output = tempfile.TemporaryFile()
        self.process = subprocess.Popen([
            "parec", "--device=tachyon_trial.monitor", "--raw", "--format=s16le",
            "--rate=48000", "--channels=1", "--latency-msec=10",
        ], stdout=self.output)
        until = time.monotonic() + 6
        while self.output.tell() < 9600:
            if time.monotonic() > until or self.process.poll() is not None:
                self.close()
                raise RuntimeError("Virtual speaker monitor did not deliver a baseline")
            time.sleep(.05)
        self.start_at = self.output.tell()

    def _stop(self):
        if self.process.poll() is None:
            self.process.terminate()
            self.process.wait(timeout=5)

    def close(self):
        try:
            self._stop()
        finally:
            self.output.close()

    def finish(self):
        try:
            time.sleep(.25)
            boundary = self.output.tell()
            # A separate, unmuted Chromium tab must be heard on this exact sink.
            self.request("second", "mute", tab=self.control_tab, muted=False)
            self.request("second", "evaluate", tab=self.control_tab, script="""(async () => {
                const ctx = new AudioContext();
                await ctx.resume();
                const osc = ctx.createOscillator();
                osc.connect(ctx.destination);
                const ended = new Promise(resolve => osc.onended = resolve);
                osc.start(); osc.stop(ctx.currentTime + 0.5);
                await ended; await ctx.close(); return true;
            })()""")
            time.sleep(.25)
            self._stop()
            self.output.seek(0)
            pcm = array("h", self.output.read())
            quiet = pcm[self.start_at//2:boundary//2]
            control = pcm[boundary//2:]
            peak = max(map(abs, quiet), default=-1)
            audible = max(map(abs, control), default=0)
            print(f"Virtual speaker measured {len(quiet)} samples, muted peak {peak}, "
                  f"unmuted control peak {audible}", flush=True)
            assert len(quiet) >= 48000*3, "Missing playback interval"
            assert audible > 1000, "Control did not reach the output monitor"
            assert 0 <= peak < 4, "Muted sound reached the output monitor"
        finally:
            self.close()
