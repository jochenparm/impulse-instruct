#!/usr/bin/env bash
# Capture an already open Kapellmeister window and its playback stream.
set -eu
exec python3 - "$@" <<'PY'
import argparse
from datetime import datetime
import json
import math
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile


def window_id():
    tree = subprocess.check_output(["xwininfo", "-root", "-tree"], text=True)
    matches = re.findall(r'^\s*(0x[0-9a-fA-F]+) "Kapellmeister":', tree, re.MULTILINE)
    if len(matches) != 1:
        raise ValueError(f"found {len(matches)} Kapellmeister windows on DISPLAY; open one or use --window-id")
    return matches[0]


def pulse_list(kind):
    return json.loads(subprocess.check_output(["pactl", "--format=json", "list", kind]))


def geometry(*target):
    info = subprocess.check_output(["xwininfo", *target], text=True, env={**os.environ, "LC_ALL": "C"})
    if "Map State: IsViewable" not in info:
        raise ValueError("the recording window must be visible")
    values = dict(re.findall(r"^\s*(Absolute upper-left [XY]|Width|Height):\s*(-?\d+)\s*$", info, re.MULTILINE))
    return tuple(int(values[k]) for k in ("Absolute upper-left X", "Absolute upper-left Y", "Width", "Height"))


def playback_stream(window):
    prop = subprocess.check_output(["xprop", "-id", window, "_NET_WM_PID"], text=True)
    pid = re.search(r"= (\d+)\s*$", prop)
    streams = [s for s in pulse_list("sink-inputs")
               if pid and s["properties"].get("application.process.id") == pid[1]]
    if len(streams) != 1:
        raise ValueError("could not identify one playback stream for this window; use --audio-source or --no-audio")
    stream, = streams
    for sink in pulse_list("sinks"):
        if sink["index"] == stream["sink"]:
            return str(stream["index"]), sink["monitor_source"]
    raise ValueError("the playback sink disappeared")


def record(args):
    display = os.environ.get("DISPLAY")
    if not display:
        raise ValueError("the recorder needs the app's X11 or XWayland DISPLAY")
    if not math.isfinite(args.seconds) or args.seconds <= 0:
        raise ValueError("--seconds must be a positive duration")
    output = args.output
    if output.suffix.lower() != ".mp4":
        raise ValueError("choose an output filename ending in .mp4")
    if output.exists():
        raise FileExistsError(f"output already exists: {output}")
    window = args.window_id or window_id()
    left, top, width, height = geometry("-id", window)
    _, _, screen_w, screen_h = geometry("-root")
    # XGetImage requires the whole rectangle to be on screen, even for a window ID.
    x, y = max(-left, 0), max(-top, 0)
    width = min(width, screen_w - left) - x
    height = min(height, screen_h - top) - y
    if width <= 0 or height <= 0:
        raise ValueError("the recording window is off screen")
    inputs = ["-thread_queue_size", "64", "-f", "x11grab", "-framerate", "30",
              "-draw_mouse", "0", "-window_id", window, "-grab_x", str(x), "-grab_y", str(y),
              "-video_size", f"{width}x{height}", "-i", display]
    stream = None
    if args.audio_source:
        inputs += ["-thread_queue_size", "64", "-f", "pulse", "-i", args.audio_source]
    elif not args.no_audio:
        index, monitor = playback_stream(window)
        stream = ["parec", "--raw", "--format=s16le", "--rate=48000", "--channels=2",
                  "--device=" + monitor, "--monitor-stream=" + index]
        inputs += ["-thread_queue_size", "64", "-f", "s16le", "-ar", "48000", "-ac", "2", "-i", "pipe:0"]

    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as tmp:
        movie = Path(tmp) / "recording.mp4"
        capture = subprocess.Popen(stream, stdout=subprocess.PIPE) if stream else None
        try:
            subprocess.run(
                ["ffmpeg", "-hide_banner", "-loglevel", "error", "-xerror", "-nostdin", *inputs,
                 "-map", "0:v:0", *([] if args.no_audio else ["-map", "1:a:0"]),
                 "-t", str(args.seconds), "-vf", "pad=ceil(iw/2)*2:ceil(ih/2)*2",
                 "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p",
                 "-c:a", "aac", "-movflags", "+faststart", str(movie)],
                stdin=capture.stdout if capture else subprocess.DEVNULL, check=True,
            )
            if capture and capture.poll() is not None:
                raise ValueError("the app's playback stream ended during recording")
        finally:
            if capture:
                capture.terminate()
                capture.stdout.close()
                capture.wait()
        os.link(movie, output)
    print(output)


parser = argparse.ArgumentParser(prog="demo/record-demo.sh", description="Record the Kapellmeister window to an H.264 MP4.")
parser.add_argument("output", nargs="?", type=Path,
                    default=Path("demo/output") / datetime.now().strftime("kapellmeister-%Y%m%d-%H%M%S.mp4"))
parser.add_argument("--seconds", type=float, default=15, help="recording length (default 15)")
parser.add_argument("--window-id", help="X11 window ID when several instances are open")
audio = parser.add_mutually_exclusive_group()
audio.add_argument("--audio-source", help="use this PulseAudio or PipeWire-Pulse source instead of the app stream")
audio.add_argument("--no-audio", action="store_true", help="record video only")
try:
    record(parser.parse_args())
except (OSError, ValueError, subprocess.CalledProcessError) as error:
    sys.exit(f"Recording failed: {error}")
except KeyboardInterrupt:
    sys.exit(130)
PY
