"""Synthetic controller helper. Logs each request and touches no desktop."""
import json
from pathlib import Path
import struct
import sys

scenario = sys.argv[2]


def send(kind, stream, payload=b"", keyframe=0, width=0, height=0, micros=0):
    header = struct.pack(">4sBBHIIIQI", b"DKLM", kind, keyframe, 0, stream, width, height, micros, len(payload))
    sys.stderr.buffer.write(header + payload)
    sys.stderr.flush()


window = dict(id=dict(kind="window", id=7), title="Acme", pid=42, x=10, y=20, width=300, height=200)
# Where input last pointed. Empty before the first action, like the real helper's.
spot = []
# A system library can log before the first packet.
print("Acme library: DKL loaded", file=sys.stderr, flush=True)
with (Path(sys.argv[1]) / scenario).open("x") as log:
    for line in sys.stdin:
        request = json.loads(line)
        op = request["op"]
        entry = request if scenario in ("pointer", "reach") else request.get("action", op)
        print(json.dumps(entry, sort_keys=True), file=log, flush=True)
        reply = {"ok": True}
        if op == "input" and "at" in request["action"]:
            x, y = request["action"]["at"]
            spot = [[window["x"] + x * window["width"], window["y"] + y * window["height"]]]
        if op == "admit":
            access = request["access"]
            if scenario == "downgrade":
                access["input"] = "shared"
            reply = {"ok": access}
        elif op == "surfaces":
            # The third title fills a page by itself.
            ids = [7, 8, 9, 10] if scenario == "pages" else [7]
            reply = {"ok": [
                window | dict(id=dict(kind="window", id=n), title="A" * 300_000 if n == 9 else "Acme")
                for n in ids
            ]}
        elif op == "reach" and request["level"] == "active":
            reply = {"error": "CAPABILITY_UNAVAILABLE"}
        elif op == "locate":
            reply = {"ok": spot}
        elif op == "input" and scenario == "obscured":
            press = request["action"]["kind"] == "press"
            reply = {"error": "ELEMENT_NOT_FOUND" if press else "TARGET_OBSCURED"}
        elif op == "input" and scenario == "uncertain":
            reply = {"error": "INPUT_UNCERTAIN"}
        elif op == "input" and scenario == "lost":
            break
        elif op == "screenshot":
            reply = {"ok": "UE5H"}
        elif op == "finish_recording":
            reply = {"ok": dict(duration_ms=1500, bytes=9)}
        elif op == "stream" and request["surface"]["id"] == 9:
            reply = {"error": "TARGET_BUSY"}
        elif op == "stream":
            stream = request["stream"]
            send(1, stream + 1, b"another stream", 1)
            send(1, stream, b"key", 1, 640, 480, 1500)
            send(3, stream, b"microphone", micros=1800)
            send(2, stream, struct.pack("<4h", 1, -1, 2, -2), micros=2000)
            if scenario == "ended":
                send(0, stream)
        print(json.dumps(reply), flush=True)
        if op == "close":
            break
