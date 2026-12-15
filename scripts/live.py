#!/usr/bin/env python3
"""Launch one local replay session. Closing GPUI tears down the session."""
import argparse
import os
from pathlib import Path
import re
import select
import signal
import subprocess as sp
import sys
import tempfile
import time
from urllib.request import urlopen
from uuid import uuid4

ROOT = Path(__file__).resolve().parents[1]
BIN = ROOT / "target/debug"


def run(args, domain, jobs):
    port = int(os.getenv("REPLAY_PORT", "9810"))
    store = f"http://127.0.0.1:{port}"
    session = args.open or args.id or uuid4().hex[:12]
    if not re.fullmatch("[a-zA-Z0-9_-]{1,100}", session):
        raise ValueError("invalid recording ID")
    objects = Path(args.root).resolve()
    if not args.open and (objects / session).exists():
        raise ValueError("recording exists; use --open or a new ID")
    os.environ.update(REPLAY_ID=session, REPLAY_DOMAIN=domain, REPLAY_WAIT="1",
                      REPLAY_STORE=store, REPLAY_PORT=str(port))
    Path(domain, "options.json").write_text('{"urn:x-mxl:option:history_duration/v1.0": 500000000}')
    print(f"Recording: {session}   Storage: {objects}   MXL: {domain}", flush=True)

    def start(name, *cmd, **opts):
        jobs[name] = sp.Popen(cmd, start_new_session=True, **opts)
        return jobs[name]

    def check():
        for name, proc in jobs.items():
            code = proc.poll()
            if code is not None and (code or name in ("blob", "playout")):
                raise RuntimeError(f"{name} exited ({code})")

    def wait_for(url, missing_ok=False):
        deadline = time.monotonic() + 15
        while True:
            check()
            try:
                with urlopen(url, timeout=1):
                    return
            except OSError as error:
                if missing_ok and getattr(error, "code", None) == 404:
                    return
                if time.monotonic() > deadline:
                    raise
                time.sleep(.05)

    start("blob", BIN / "blob", objects)
    manifest = f"{store}/replay/{session}/proxy/manifest"
    wait_for(manifest, missing_ok=not args.open)
    start("playout", BIN / "playout")
    deadline = time.monotonic() + 10
    while not Path(domain, "program.ready").exists():
        check()
        if time.monotonic() > deadline:
            raise TimeoutError("Program flow not ready")
        time.sleep(.02)
    if not args.open:
        for track in ("archive", "proxy"):
            start(track, BIN / "record", track)
        camera = start("camera", BIN / "camera", *([str(args.frames)] if args.frames else []))
        print(f"Stop just the camera: kill -INT {camera.pid}", flush=True)
        if sys.stdin.isatty():
            print("Or press Enter in this terminal to stop capture and keep replay running.")
        wait_for(manifest)
    ui = None if args.headless else start("operator", BIN / "replay-player", "--live")
    if not args.headless and not args.no_monitor:
        monitor = start("monitor", BIN / "monitor", stdout=sp.PIPE)
        start("window", "ffplay", "-loglevel", "error", "-window_title", "MXL Program",
              "-x", "800", "-y", "450", "-f", "v210", "-video_size", "1920x1080",
              "-framerate", "50", "-vf",
              "drawbox=x=80:y=880:w=500:h=115:color=black@0.75:t=fill,"
              "drawtext=text='MXL  /  REPLAY':x=112:y=913:fontsize=48:fontcolor=white",
              "-i", "-", stdin=monitor.stdout)
        monitor.stdout.close()
    while ui is None or ui.poll() is None:
        if not args.open and camera.poll() is None and sys.stdin.isatty():
            if select.select([sys.stdin], [], [], 0)[0] and sys.stdin.readline():
                camera.send_signal(signal.SIGINT)
        if "window" in jobs and jobs["window"].poll() is not None:
            if jobs["window"].returncode:
                raise RuntimeError("ffplay failed")
            break
        check()
        time.sleep(.1)
    if ui and ui.returncode:
        raise RuntimeError(f"GPUI exited ({ui.returncode})")


def shutdown(jobs):
    camera = jobs.get("camera")
    if camera and camera.poll() is None:
        camera.send_signal(signal.SIGINT)
        try:
            camera.wait(timeout=6)
        except sp.TimeoutExpired:
            print("Camera drain timeout", file=sys.stderr)
    for proc in reversed(list(jobs.values())):
        if proc.poll() is None:
            proc.terminate()
    for proc in jobs.values():
        try:
            proc.wait(timeout=2)
        except sp.TimeoutExpired:
            proc.kill()
            proc.wait()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--id", help="new recording ID (default: random)")
    mode.add_argument("--open", help="replay an existing recording without starting the camera")
    parser.add_argument("--frames", type=int, help="stop capture after N frames")
    parser.add_argument("--root", default=ROOT / "recordings")
    parser.add_argument("--no-monitor", action="store_true")
    parser.add_argument("--headless", action="store_true", help="serve a remote operator without local windows")
    args = parser.parse_args()
    if args.frames is not None and args.frames <= 0:
        parser.error("--frames must be positive")
    jobs = {}
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    with tempfile.TemporaryDirectory(dir="/dev/shm", prefix="replay-") as domain:
        try:
            run(args, domain, jobs)
        except KeyboardInterrupt:
            pass
        finally:
            shutdown(jobs)
