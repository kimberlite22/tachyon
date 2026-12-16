"""Windows runner only. Observe output levels, never record desktop audio."""
import ctypes as c
import io
import math
import os
import struct
import threading
import time
import uuid
import wave
import winsound


def guid(value):
    return c.create_string_buffer(uuid.UUID(value).bytes_le, 16)


def com_call(obj, index, types, *args):
    vtable = c.cast(obj, c.POINTER(c.POINTER(c.c_void_p))).contents
    method = c.WINFUNCTYPE(c.HRESULT, c.c_void_p, *types)(vtable[index])
    method(obj, *args)


def sample(stop, ready, result):
    ole = c.OleDLL("ole32")
    ptr = c.c_void_p
    enumerator, device, meter = ptr(), ptr(), ptr()
    ole.CoInitializeEx(None, 0)
    try:
        # IMMDeviceEnumerator -> default eRender/eMultimedia -> IAudioMeterInformation.
        ole.CoCreateInstance(guid("bcde0395-e52f-467c-8e3d-c4579291692e"), None, 1,
                             guid("a95664d2-9614-4f35-a746-de8db63617e6"), c.byref(enumerator))
        com_call(enumerator, 4, (c.c_int, c.c_int, ptr), 0, 1, c.byref(device))
        com_call(device, 3, (ptr, c.c_int, ptr, ptr),
                 guid("c02216f6-8c67-4b5b-9d00-d008e73e0064"), 23, None, c.byref(meter))
        value = c.c_float()
        while not stop.is_set():
            com_call(meter, 3, (ptr,), c.byref(value))
            result.append(value.value)
            ready.set()
            stop.wait(0.003)
    except OSError as error:
        print("Windows speaker meter unavailable:", error, flush=True)
    finally:
        for obj in [meter, device, enumerator]:
            if obj:
                com_call(obj, 2, ())
        ole.CoUninitialize()
        ready.set()


class SpeakerMeter:
    def __init__(self):
        self.stop = threading.Event()
        self.samples = []
        self.worker = None

    def start(self):
        if os.getenv("GITHUB_ACTIONS") != "true":
            return
        ready = threading.Event()
        self.worker = threading.Thread(target=sample, daemon=True, args=(self.stop, ready, self.samples))
        self.worker.start()
        if not ready.wait(5):
            raise TimeoutError("Windows speaker meter startup")
        if self.samples:
            time.sleep(.15)
            self.baseline = max(self.samples)
            self.start_at = len(self.samples)

    def finish(self):
        if not self.samples:
            print("No render endpoint. Physical output check skipped.", flush=True)
            return
        end = len(self.samples)
        # Positive control goes directly to the runner device, outside the muted browser.
        clip = io.BytesIO()
        with wave.open(clip, "wb") as w:
            w.setparams((1, 2, 16000, 0, "NONE", "PCM"))
            w.writeframes(b"".join(struct.pack("<h", int(12000 * math.sin(i * math.pi / 8)))
                                   for i in range(4000)))
        winsound.PlaySound(clip.getvalue(), winsound.SND_MEMORY)
        time.sleep(.08)
        self.stop.set()
        self.worker.join(2)
        peak = max(self.samples[self.start_at:end], default=-1)
        control = max(self.samples[end:], default=0)
        print(f"Output peaks before={self.baseline}, during={peak}, control={control}", flush=True)
        if control <= 0.001 or self.baseline > 0.001:
            print("No clean positive control. Output isolation not verified.", flush=True)
            return
        assert 0 <= peak < 0.001, "Audio reached the output device during muted playback"
