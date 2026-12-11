#!/usr/bin/env python3
"""Live sampled-FPS overlay for a running guest (stdlib only).

Connects to QMP (default 127.0.0.1:4444), repeatedly takes
screendumps (PNG first, PPM fallback, via ``measure-fps.py``), hashes
each frame, and shows a sliding-window estimate in a small
always-on-top window: sampled frame-change rate, distinct-hash rate,
effective sampling rate, per-dump durations, PNG/PPM counts, and QMP
guest status. ``--no-window`` prints the same stats to the console.

This is a framebuffer-*change* estimate from sampled screendumps, not
a renderer-reported FPS: it is capped by the sampling interval, it
under-reads static screens, and a format switch (PNG<->PPM) can look
like a picture change. Frequent screendumps also pause/occupy the
guest briefly, so run it between supervisor operations on an
animated screen (title/login), not during savevm or supervisor
screendumps. The script only ever sends ``qmp_capabilities``,
``screendump``, and ``query-status``; it never quits or powers down
the guest. Closing the window or Ctrl-C disconnects.

Usage:
    python scripts/fps-overlay.py [--port 4444] [--interval 0.25]
                                  [--window-seconds 10] [--no-window]
"""

import argparse
import hashlib
import importlib.util
import math
import queue
import sys
import threading
import time
from collections import deque, namedtuple
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location(
    "zero_sail_measure_fps", SCRIPT_DIR / "measure-fps.py"
)
measure_fps = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(measure_fps)

QMPError = measure_fps.QMPError
QmpClient = measure_fps.QmpClient
screendump_frame = measure_fps.screendump_frame

FrameEvent = namedtuple(
    "FrameEvent", ["ts", "digest", "changed", "dump_duration", "fmt"]
)


def prune(events, now, window_seconds):
    """Drop events older than the window (always keep at least 2)."""
    cutoff = now - window_seconds
    while len(events) > 2 and events[0].ts < cutoff:
        events.popleft()


def estimate(events, now, *, status="?", frames_total=0, failures=0,
             png_count=0, ppm_count=0):
    """Sliding-window rates from sampled frame events (pure function)."""
    samples = len(events)
    if samples == 0:
        return {
            "ready": False, "status": status, "samples": 0,
            "frames_total": frames_total, "failures": failures,
            "distinct": 0, "distinct_ratio": 0.0, "changed": 0,
            "span": 0.0, "sample_rate": 0.0, "distinct_rate": 0.0,
            "changed_rate": 0.0, "dump_mean_ms": 0.0, "dump_max_ms": 0.0,
            "png_count": png_count, "ppm_count": ppm_count,
            "saturated": False,
        }
    span = now - events[0].ts
    distinct = len({e.digest for e in events})
    changed = sum(1 for e in events if e.changed)
    dumps = [e.dump_duration for e in events]
    usable = span > 0 and samples > 1
    return {
        "ready": usable and span >= 1.0,
        "status": status,
        "samples": samples,
        "frames_total": frames_total,
        "failures": failures,
        "distinct": distinct,
        "distinct_ratio": distinct / samples if samples else 0.0,
        "changed": changed,
        "span": span,
        "sample_rate": samples / span if usable else 0.0,
        "distinct_rate": distinct / span if usable else 0.0,
        "changed_rate": changed / span if usable else 0.0,
        "dump_mean_ms": (sum(dumps) / len(dumps) * 1000.0) if dumps else 0.0,
        "dump_max_ms": (max(dumps) * 1000.0) if dumps else 0.0,
        "png_count": png_count,
        "ppm_count": ppm_count,
        "saturated": samples > 3 and distinct / samples >= 0.9,
    }


def format_stats(s, interval):
    cap = 1.0 / interval if interval > 0 else 0.0
    state = "ready" if s["ready"] else "warming up"
    warn = " SAMPLING-LIMITED" if s["saturated"] else ""
    return (
        f"[{state}] guest={s['status']} "
        f"FPS~{s['changed_rate']:.2f}/s changes "
        f"({s['changed']} changed / {s['samples']} samples in "
        f"{s['span']:.1f}s) distinct~{s['distinct_rate']:.2f}/s "
        f"ratio={s['distinct_ratio']:.3f} "
        f"sample={s['sample_rate']:.2f}/s (cap {cap:.2f}/s) "
        f"dump mean {s['dump_mean_ms']:.1f}ms max {s['dump_max_ms']:.1f}ms "
        f"PNG {s['png_count']} PPM {s['ppm_count']} "
        f"failures={s['failures']}{warn}"
    )


def format_stats_multiline(s, interval):
    """Compact multi-line stats for the overlay window."""
    cap = 1.0 / interval if interval > 0 else 0.0
    warn = "\nSAMPLING-LIMITED" if s["saturated"] else ""
    return (
        f"guest={s['status']}  samples={s['samples']} "
        f"({s['span']:.1f}s)\n"
        f"changes {s['changed']} -> {s['changed_rate']:.2f}/s  "
        f"distinct {s['distinct']} -> {s['distinct_rate']:.2f}/s "
        f"({s['distinct_ratio']:.3f})\n"
        f"sample {s['sample_rate']:.2f}/s (cap {cap:.2f}/s)  "
        f"dump mean {s['dump_mean_ms']:.0f}ms max "
        f"{s['dump_max_ms']:.0f}ms\n"
        f"PNG {s['png_count']} PPM {s['ppm_count']} "
        f"failures={s['failures']}{warn}"
    )


def worker(args, stats_queue, stop):
    out_dir = args.out.resolve()
    client = None
    events = deque()
    previous = None
    frames_total = 0
    failures = 0
    png_count = 0
    ppm_count = 0
    index = 0
    try:
        out_dir.mkdir(parents=True, exist_ok=True)
        client = QmpClient.connect(args.port)
        client.execute("qmp_capabilities")
    except (QMPError, OSError) as e:
        stats_queue.put({"error": f"QMP connect/negotiate failed: {e}"})
        return
    paths = [out_dir / "overlay-a.png", out_dir / "overlay-b.png"]
    planned = time.monotonic()
    try:
        while not stop.is_set():
            now = time.monotonic()
            if planned > now:
                if stop.wait(timeout=min(planned - now, 0.25)):
                    break
                continue
            dump_start = time.monotonic()
            try:
                path, fmt = screendump_frame(client, paths[index % 2])
                digest = hashlib.sha256(path.read_bytes()).hexdigest()
            except (QMPError, OSError) as e:
                failures += 1
                stats_queue.put({"error": f"screendump failed: {e}"})
                break
            dump_end = time.monotonic()
            if fmt == "png":
                png_count += 1
            else:
                ppm_count += 1
            changed = previous is not None and digest != previous
            previous = digest
            events.append(
                FrameEvent(dump_end, digest, changed,
                           dump_end - dump_start, fmt)
            )
            prune(events, dump_end, args.window_seconds)
            frames_total += 1
            index += 1
            try:
                status_obj = client.execute("query-status")
                status = (
                    status_obj.get("status", "?")
                    if isinstance(status_obj, dict)
                    else "?"
                )
            except QMPError:
                status = "?"
            stats_queue.put(
                estimate(
                    events, dump_end, status=status,
                    frames_total=frames_total, failures=failures,
                    png_count=png_count, ppm_count=ppm_count,
                )
            )
            planned += args.interval
            if planned < time.monotonic():
                planned = time.monotonic()
    finally:
        if client is not None:
            client.close()


def run_console(args, stats_queue, stop):
    print(
        "Zero Sail FPS overlay (console): sampled frame-change "
        f"estimate, cap {1.0 / args.interval:.2f}/s. Ctrl-C to stop.",
        flush=True,
    )
    try:
        while not stop.is_set():
            try:
                stats = stats_queue.get(timeout=0.5)
            except queue.Empty:
                continue
            if "error" in stats:
                print(f"error: {stats['error']}", file=sys.stderr, flush=True)
                return 1
            print(format_stats(stats, args.interval), flush=True)
    except KeyboardInterrupt:
        stop.set()
        return 130
    return 0


def run_gui(args, stats_queue, stop):
    try:
        import tkinter as tk
    except ImportError:
        print(
            "error: tkinter unavailable; rerun with --no-window",
            file=sys.stderr,
        )
        return 1
    root = tk.Tk()
    root.title("Zero Sail FPS (sampled)")
    root.attributes("-topmost", True)
    if args.alpha < 1.0:
        try:
            root.attributes("-alpha", args.alpha)
        except tk.TclError:
            pass
    bg = "#101510"
    root.configure(bg=bg)
    big = tk.Label(
        root, text="--.- FPS~", bg=bg, fg="#9dff57",
        font=("Consolas", 28, "bold"),
    )
    big.pack(padx=12, pady=(8, 0))
    detail = tk.Label(
        root,
        text="guest=?  samples=0 (0.0s)\n"
             "changes 0 -> 0.00/s  distinct 0 -> 0.00/s\n"
        "sample 0.00/s  dump mean 0ms max 0ms\n"
        "PNG 0 PPM 0 failures=0",
        bg=bg, fg="#e8f5e9", justify="left",
        font=("Consolas", 9),
    )
    detail.pack(padx=12, pady=(0, 8))

    # Place in the chosen screen corner so it is visible over the
    # QEMU window straight away; the user can drag it afterwards.
    root.update_idletasks()
    width = max(root.winfo_reqwidth(), 300)
    height = max(root.winfo_reqheight(), 90)
    screen_w = root.winfo_screenwidth()
    screen_h = root.winfo_screenheight()
    margin = 12
    if args.corner.startswith("top-"):
        y = margin
    else:
        y = max(screen_h - height - margin, 0)
    if args.corner.endswith("right"):
        x = max(screen_w - width - margin, 0)
    else:
        x = margin
    root.geometry(f"{width}x{height}+{x}+{y}")

    def poll():
        latest = None
        try:
            while True:
                latest = stats_queue.get_nowait()
        except queue.Empty:
            pass
        if latest is not None:
            if "error" in latest:
                big.config(text="QMP error")
                detail.config(text=str(latest["error"])[:300])
                stop.set()
            else:
                big.config(
                    text=(
                        f"{latest['changed_rate']:.1f} FPS~"
                        if latest["ready"]
                        else "… FPS~"
                    )
                )
                detail.config(
                    text=format_stats_multiline(latest, args.interval)
                )
        if not stop.is_set():
            root.after(100, poll)

    def on_close():
        stop.set()
        root.destroy()

    root.protocol("WM_DELETE_WINDOW", on_close)
    poll()
    root.mainloop()
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=4444,
                        help="QMP TCP port on 127.0.0.1 (default: 4444)")
    parser.add_argument("--interval", type=float, default=0.25,
                        help="target seconds between screendumps "
                             "(default: 0.25; sampling cap is 1/interval)")
    parser.add_argument("--window-seconds", type=float, default=10.0,
                        help="sliding estimation window in seconds "
                             "(default: 10)")
    parser.add_argument("--out", type=Path, default=Path("images/fps-overlay"),
                        help="directory for the two alternating overlay "
                             "frames (default: images/fps-overlay)")
    parser.add_argument("--no-window", action="store_true",
                        help="print stats to the console instead of "
                             "showing the overlay window")
    parser.add_argument("--corner", default="top-right",
                        choices=["top-left", "top-right", "bottom-left",
                                 "bottom-right"],
                        help="initial overlay window corner "
                             "(default: top-right; drag it afterwards)")
    parser.add_argument("--alpha", type=float, default=1.0,
                        help="overlay window opacity, 0.05-1.0 "
                             "(default: 1.0)")
    args = parser.parse_args(argv)

    if not 1 <= args.port <= 65535:
        parser.error("--port must be between 1 and 65535")
    if not math.isfinite(args.interval) or args.interval <= 0:
        parser.error("--interval must be positive and finite")
    if not math.isfinite(args.window_seconds) or args.window_seconds < 2:
        parser.error("--window-seconds must be finite and at least 2")
    if not math.isfinite(args.alpha) or not 0.05 <= args.alpha <= 1.0:
        parser.error("--alpha must be between 0.05 and 1.0")

    stats_queue = queue.Queue()
    stop = threading.Event()
    thread = threading.Thread(
        target=worker, args=(args, stats_queue, stop), daemon=True
    )
    thread.start()
    if args.no_window:
        return run_console(args, stats_queue, stop)
    return run_gui(args, stats_queue, stop)


if __name__ == "__main__":
    sys.exit(main())
