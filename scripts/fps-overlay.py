#!/usr/bin/env python3
"""Live sampled-FPS overlay for a running guest (stdlib only).

Connects to QMP (default 127.0.0.1:4444), repeatedly takes
screendumps (PNG first, PPM fallback, via ``measure-fps.py``), hashes
each frame, and shows a sliding-window estimate in a small
always-on-top window: sampled frame-change rate, distinct-hash rate,
effective sampling rate, per-dump durations, PNG/PPM counts, and QMP
guest status. ``--no-window`` prints the same stats to the console.
``--title-only`` creates no window at all: it logs stats to stderr
and writes the live FPS~ into the QEMU window title instead.

This is a framebuffer-*change* estimate from sampled screendumps, not
a renderer-reported FPS: it is capped by the sampling interval, it
under-reads static screens, and a format switch (PNG<->PPM) can look
like a picture change. Frequent screendumps also pause/occupy the
guest briefly, so use it on an animated screen (title/login).
Each dump uses a short-lived QMP connection (released between
dumps, like the supervisor's own per-operation sessions) so a
concurrent supervisor screendump is not starved; a dump that
only fails transiently is retried with backoff instead of
ending the overlay. The script only ever sends ``qmp_capabilities``,
``screendump``, and ``query-status``; it never quits or powers down
the guest. Closing the window or Ctrl-C disconnects.

Usage:
    python scripts/fps-overlay.py [--port 4444] [--interval 0.25]
                                  [--window-seconds 10] [--no-window]
                                  [--title-only | --integrate]
"""

import argparse
import hashlib
import importlib.util
import math
import queue
import sys
import threading
import time
import traceback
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
    # Short-lived QMP session per dump (connect -> qmp_capabilities ->
    # screendump -> query-status -> disconnect), mirroring the
    # supervisor's own per-operation pattern in src/supervisor.rs.
    # QEMU's TCP QMP chardev serves one client at a time, so the old
    # held-open connection starved every supervisor screendump/savevm/
    # quit for its whole run (10 s greeting timeout or 15 s connect
    # retry, then "not captured (QMP connect failed)"). Holding the
    # slot only for the few ms a dump takes leaves it free between
    # dumps; both sides' connect retries (15 s here, 15 s/10 s in the
    # supervisor) are far longer than the other's hold time.
    out_dir = args.out.resolve()
    events = deque()
    previous = None
    frames_total = 0
    failures = 0
    consecutive_failures = 0
    png_count = 0
    ppm_count = 0
    index = 0
    status = "?"
    try:
        out_dir.mkdir(parents=True, exist_ok=True)
    except OSError as e:
        stats_queue.put({"error": f"cannot create output dir: {e}"})
        return
    paths = [out_dir / "overlay-a.png", out_dir / "overlay-b.png"]
    planned = time.monotonic()
    while not stop.is_set():
        now = time.monotonic()
        if planned > now:
            if stop.wait(timeout=min(planned - now, 0.25)):
                break
            continue
        client = None
        try:
            client = QmpClient.connect(args.port)
            client.execute("qmp_capabilities")
            # Keep dump duration comparable to the old held-connection
            # figure (screendump + hash), excluding connect overhead.
            dump_start = time.monotonic()
            path, fmt = screendump_frame(client, paths[index % 2])
            digest = hashlib.sha256(path.read_bytes()).hexdigest()
            try:
                status_obj = client.execute("query-status")
                status = (
                    status_obj.get("status", "?")
                    if isinstance(status_obj, dict)
                    else "?"
                )
            except QMPError:
                status = "?"
        except (QMPError, OSError) as e:
            # Transient contention (e.g. the supervisor holds QMP for
            # one dump) must not kill monitoring: count it, report
            # rising failures via a normal stats update, back off
            # (stop-aware via the planned-time wait above), and retry.
            # Only a sustained outage is fatal, preserving the old
            # error path for GUIs/console.
            failures += 1
            consecutive_failures += 1
            if consecutive_failures >= 5:
                stats_queue.put(
                    {"error": f"screendump failed "
                              f"({consecutive_failures}x): {e}"}
                )
                break
            stats_queue.put(
                estimate(
                    events, time.monotonic(), status=status,
                    frames_total=frames_total, failures=failures,
                    png_count=png_count, ppm_count=ppm_count,
                )
            )
            delay = min(0.5 * 2 ** (consecutive_failures - 1), 4.0)
            planned = time.monotonic() + delay
            continue
        finally:
            if client is not None:
                client.close()
        consecutive_failures = 0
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
        stats_queue.put(
            estimate(
                events, dump_end, status=status,
                frames_total=frames_total, failures=failures,
                png_count=png_count, ppm_count=ppm_count,
            )
        )
        # Start-to-start schedule; if the dump overran its slot,
        # restart from now instead of bursting to catch up.
        planned += args.interval
        if planned < time.monotonic():
            planned = time.monotonic()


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


def _process_image_name(pid):
    """Full executable path for a pid (Windows only, best effort)."""
    try:
        import ctypes

        kernel32 = ctypes.windll.kernel32
        handle = kernel32.OpenProcess(0x1000, False, pid)  # QUERY_LIMITED
        if not handle:
            return ""
        try:
            buf = ctypes.create_unicode_buffer(1024)
            size = ctypes.c_ulong(1024)
            if kernel32.QueryFullProcessImageNameW(
                handle, 0, buf, ctypes.byref(size)
            ):
                return buf.value
            return ""
        finally:
            kernel32.CloseHandle(handle)
    except Exception:
        return ""


def _window_title(hwnd):
    try:
        import ctypes

        user32 = ctypes.windll.user32
        length = user32.GetWindowTextLengthW(hwnd)
        buf = ctypes.create_unicode_buffer(length + 1)
        user32.GetWindowTextW(hwnd, buf, length + 1)
        return buf.value
    except Exception:
        return ""


def _window_rect(hwnd):
    """(left, top, right, bottom) for hwnd, or None (Windows only)."""
    try:
        import ctypes
        from ctypes import wintypes

        rect = wintypes.RECT()
        if ctypes.windll.user32.GetWindowRect(hwnd, ctypes.byref(rect)):
            return (rect.left, rect.top, rect.right, rect.bottom)
        return None
    except Exception:
        return None


def _is_iconic(hwnd) -> bool:
    """True if hwnd is minimised (Windows only; False on error)."""
    try:
        import ctypes

        return bool(ctypes.windll.user32.IsIconic(hwnd))
    except Exception:
        return False


def find_qemu_window():
    """Handle of the visible QEMU SDL window, or None (Windows only)."""
    try:
        import ctypes
        from ctypes import wintypes
    except Exception:
        return None
    user32 = ctypes.windll.user32
    found = []
    proc_type = ctypes.WINFUNCTYPE(
        wintypes.BOOL, wintypes.HWND, wintypes.LPARAM
    )

    def callback(hwnd, _lparam):
        if not user32.IsWindowVisible(hwnd):
            return True
        rect = _window_rect(hwnd)
        if not rect or rect[2] - rect[0] < 300 or rect[3] - rect[1] < 200:
            return True
        pid = wintypes.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
        image = _process_image_name(pid.value).lower()
        if "qemu-system" in image:
            found.append(("image", hwnd))
        elif "qemu" in _window_title(hwnd).lower():
            # Title-only matches are a fallback: any window mentioning
            # QEMU (a terminal running a qemu command, a browser tab)
            # must not win over a real qemu-system window.
            found.append(("title", hwnd))
        return True

    user32.EnumWindows(proc_type(callback), 0)
    for kind, hwnd in found:
        if kind == "image":
            return hwnd
    return found[0][1] if found else None


def _child_windows(hwnd):
    """All descendant window handles of hwnd (Windows only)."""
    try:
        import ctypes
        from ctypes import wintypes

        found = []
        proc_type = ctypes.WINFUNCTYPE(
            wintypes.BOOL, wintypes.HWND, wintypes.LPARAM
        )

        def callback(child, _lparam):
            found.append(child)
            return True

        ctypes.windll.user32.EnumChildWindows(hwnd, proc_type(callback), 0)
        return found
    except Exception:
        return []


def set_click_through(hwnd, apply_colour_key=True):
    """Add WS_EX_TRANSPARENT to a window (Windows).

    For the top-level Tk window, ``-transparentcolor`` already puts
    it in layered mode with a colour key; externally flipping the
    style bits resets those attributes, so reapply the colour key
    (#ff00ff, COLORREF 0x00FF00FF) afterwards or the panel
    disappears. Child windows (the canvas) only get the
    WS_EX_TRANSPARENT bit — layered styling them would break Tk
    drawing — but without it the canvas eats every mouse click
    over the QEMU window (title-bar drags included).
    """
    try:
        import ctypes

        user32 = ctypes.windll.user32
        user32.GetWindowLongPtrW.restype = ctypes.c_ssize_t
        user32.GetWindowLongPtrW.argtypes = [ctypes.c_void_p, ctypes.c_int]
        user32.SetWindowLongPtrW.restype = ctypes.c_ssize_t
        user32.SetWindowLongPtrW.argtypes = [
            ctypes.c_void_p, ctypes.c_int, ctypes.c_ssize_t,
        ]
        ex = user32.GetWindowLongPtrW(hwnd, -20)  # GWL_EXSTYLE
        if apply_colour_key:
            user32.SetWindowLongPtrW(
                hwnd, -20, ex | 0x80000 | 0x20  # LAYERED | TRANSPARENT
            )
            user32.SetWindowPos.restype = ctypes.c_bool
            user32.SetWindowPos.argtypes = [
                ctypes.c_void_p, ctypes.c_void_p, ctypes.c_int,
                ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_uint,
            ]
            # SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED
            user32.SetWindowPos(
                hwnd, None, 0, 0, 0, 0,
                0x0001 | 0x0002 | 0x0010 | 0x0020,
            )
            # LWA_COLORKEY with #ff00ff as COLORREF (0x00BBGGRR).
            user32.SetLayeredWindowAttributes(
                hwnd, 0x00FF00FF, 0, 0x00000001
            )
        else:
            user32.SetWindowLongPtrW(hwnd, -20, ex | 0x20)  # TRANSPARENT
    except Exception:
        pass


def _hide_console_window():
    """Hide this process's console window (Windows, best effort)."""
    try:
        import ctypes

        kernel32 = ctypes.windll.kernel32
        user32 = ctypes.windll.user32
        hwnd = kernel32.GetConsoleWindow()
        if hwnd:
            user32.ShowWindow(hwnd, 0)  # SW_HIDE
    except Exception:
        pass


def _set_window_pos(hwnd, left, top, width, height):
    """Move/resize a window to absolute screen coords (Windows).

    Returns True only if SetWindowPos reported success.
    """
    try:
        import ctypes

        user32 = ctypes.windll.user32
        user32.SetWindowPos.restype = ctypes.c_bool
        user32.SetWindowPos.argtypes = [
            ctypes.c_void_p, ctypes.c_void_p, ctypes.c_int, ctypes.c_int,
            ctypes.c_int, ctypes.c_int, ctypes.c_uint,
        ]
        # SWP_NOZORDER | SWP_NOACTIVATE (keep topmost z-order/active win)
        return bool(user32.SetWindowPos(
            hwnd, None, left, top, width, height, 0x0004 | 0x0010
        ))
    except Exception:
        return False


def set_window_title(hwnd, title):
    try:
        import ctypes

        ctypes.windll.user32.SetWindowTextW(hwnd, title)
    except Exception:
        pass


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


def run_integrated(args, stats_queue, stop):
    """Transparent click-through graph panel aligned to the QEMU window.

    The overlay window covers exactly the QEMU window rect (tracked
    continuously), with a magenta colour-key so only the drawn panel
    is visible, and WS_EX_TRANSPARENT so mouse input passes through
    to QEMU/SDL underneath. Esc (or Ctrl-C in the terminal) closes
    it; closing restores the QEMU window title, which is also updated
    with the live FPS~ value while running.
    """
    # Hide before any Tk window exists (main() already does this;
    # idempotent, and covers direct callers of run_integrated()).
    _hide_console_window()
    try:
        import tkinter as tk
    except ImportError:
        print(
            "error: tkinter unavailable; rerun with --no-window",
            file=sys.stderr,
        )
        return 1
    colour_key = "#ff00ff"
    root = tk.Tk()
    root.title("Zero Sail FPS (integrated)")
    root.configure(bg=colour_key)
    root.overrideredirect(True)
    try:
        root.attributes("-topmost", True)
        root.attributes("-transparentcolor", colour_key)
    except tk.TclError:
        pass
    canvas = tk.Canvas(root, bg=colour_key, highlightthickness=0)
    canvas.pack(fill="both", expand=True)
    root.geometry("800x600+100+100")

    state = {
        "hwnd": None, "title0": None, "title_hwnd": None, "rect": None,
        "latest": None, "history": [], "last_frames": -1,
        "closed": False, "polls": 0, "last_find": 0.0,
        "drawn": None, "last_title": None,
    }

    def apply_click_through():
        tops = []
        for target in (root.winfo_id(), root.wm_frame()):
            try:
                # wm_frame() returns a hex string like "0x10094e".
                handle = int(str(target), 0)
            except Exception:
                continue
            if handle not in tops:
                tops.append(handle)
        children = []
        for top in tops:
            set_click_through(top, apply_colour_key=True)
            for child in _child_windows(top):
                if child not in children and child not in tops:
                    children.append(child)
        for child in children:
            set_click_through(child, apply_colour_key=False)

    def restore_title():
        if state["title_hwnd"] and state["title0"] is not None:
            set_window_title(state["title_hwnd"], state["title0"])

    def close():
        if state["closed"]:
            return
        state["closed"] = True
        restore_title()
        stop.set()
        root.destroy()

    root.bind("<Escape>", lambda _event: close())

    def draw(width, height, stats):
        if canvas.winfo_width() != width or canvas.winfo_height() != height:
            canvas.configure(width=width, height=height)
            # Apply the new requested size to the packed canvas now
            # (isolated Tk test: configure + idle tasks resizes the
            # canvas in the same tick after an external Win32 move;
            # without it the canvas keeps its stale size this frame).
            root.update_idletasks()
        canvas.delete("all")
        panel_w, panel_h = args.panel_width, args.panel_height
        if args.panel_corner.endswith("right"):
            x0 = max(width - 10 - panel_w, 0)
        else:
            x0 = 12
        if args.panel_corner.startswith("bottom"):
            y0 = max(height - 10 - panel_h, 38)
        else:
            y0 = 38
        x1 = min(x0 + panel_w, width - 10)
        y1 = min(y0 + panel_h, height - 10)
        if x1 <= x0 or y1 <= y0:
            return
        canvas.create_rectangle(
            x0, y0, x1, y1, fill="#0d120d", outline="#9dff57", width=2
        )
        if stats is None:
            canvas.create_text(
                x0 + 14, y0 + 34, anchor="w", fill="#9dff57",
                font=("Consolas", 24, "bold"),
                text="waiting for samples…",
            )
            return
        if "error" in stats:
            canvas.create_text(
                x0 + 14, y0 + 34, anchor="w", fill="#ff6b6b",
                font=("Consolas", 22, "bold"), text="QMP error",
            )
            canvas.create_text(
                x0 + 14, y0 + 66, anchor="w", fill="#e8f5e9",
                font=("Consolas", 9, "bold"),
                text=str(stats["error"])[:70],
            )
            return
        cap = 1.0 / args.interval if args.interval > 0 else 0.0
        big_text = (
            f"{stats['changed_rate']:.1f} FPS~"
            if stats["ready"] else "--.- FPS~"
        )
        canvas.create_text(
            x0 + 14, y0 + 36, anchor="w", fill="#9dff57",
            font=("Consolas", 30, "bold"), text=big_text,
        )
        canvas.create_text(
            x1 - 12, y0 + 18, anchor="e", fill="#ffd757",
            font=("Consolas", 9, "bold"),
            text=f"{stats['status']} · {stats['samples']} samples",
        )
        lines = format_stats_multiline(stats, args.interval).splitlines()
        # format_stats_multiline appends SAMPLING-LIMITED as its own
        # line; draw() adds a dedicated bold copy below, so drop the
        # trailing duplicate instead of showing it twice.
        if lines and lines[-1] == "SAMPLING-LIMITED":
            lines.pop()
        canvas.create_text(
            x0 + 14, y0 + 66, anchor="nw", fill="#e8f5e9",
            font=("Consolas", 9), justify="left",
            text="\n".join(lines[1:]),
        )
        if stats["saturated"]:
            canvas.create_text(
                x0 + 14, y0 + 118, anchor="w", fill="#ffd757",
                font=("Consolas", 9, "bold"), text="SAMPLING-LIMITED",
            )
        # Graph grows with panel height: fixed top, bottom anchored.
        # Clamp so a panel clipped by a short window never inverts.
        gy0, gy1 = y0 + 130, y1 - 10
        gy1 = max(gy1, gy0 + 10)
        gx0, gx1 = x0 + 14, x1 - 14
        canvas.create_text(
            gx0 + 6, gy0 + 11, anchor="w", fill="#9db8a0",
            font=("Consolas", 8),
            text=f"frame-change history (cap {cap:.1f}/s)",
        )
        canvas.create_rectangle(
            gx0, gy0, gx1, gy1, outline="#355e3b", width=1
        )
        history = state["history"]
        if len(history) > 1:
            max_value = max(max(history) * 1.25, cap, 1.0)
            if cap < max_value:
                cap_y = gy1 - (cap / max_value) * (gy1 - gy0)
                canvas.create_line(
                    gx0, cap_y, gx1, cap_y, fill="#56765e",
                    width=1, dash=(3, 3),
                )
            span = 119
            points = []
            for index, value in enumerate(history):
                px = gx1 - (len(history) - 1 - index) * (gx1 - gx0) / span
                py = gy1 - (value / max_value) * (gy1 - gy0)
                points += [px, py]
            canvas.create_line(points, fill="#ffd757", width=2)

    def track():
        hwnd = state["hwnd"]
        rect = _window_rect(hwnd) if hwnd else None
        if (rect is None or rect[2] - rect[0] < 300
                or rect[3] - rect[1] < 200 or _is_iconic(hwnd)):
            # find_qemu_window() enumerates every window and queries
            # each process image; at poll rate that is wasteful while
            # QEMU is absent/minimised, so retry at most once a second.
            now = time.monotonic()
            if state["last_find"] == 0.0 or now - state["last_find"] >= 1.0:
                state["last_find"] = now
                hwnd = find_qemu_window()
                state["hwnd"] = hwnd
                if hwnd and state["title_hwnd"] != hwnd:
                    # Capture the pristine title per QEMU window; a
                    # replacement window must not inherit the old
                    # window's saved title.
                    if (state["title_hwnd"] is not None
                            and state["title_hwnd"] != hwnd
                            and state["title0"] is not None):
                        set_window_title(
                            state["title_hwnd"], state["title0"]
                        )
                    state["title_hwnd"] = hwnd
                    found_title = _window_title(hwnd)
                    # A previous force-killed overlay may have left
                    # its FPS title behind; pristine title is QEMU.
                    state["title0"] = (
                        "QEMU" if "FPS~" in found_title else found_title
                    )
                rect = _window_rect(hwnd) if hwnd else None
            if rect and (rect[2] - rect[0] < 300
                         or rect[3] - rect[1] < 200 or _is_iconic(hwnd)):
                rect = None
        if rect and rect != state["rect"]:
            first = state["rect"] is None
            width = rect[2] - rect[0]
            height = rect[3] - rect[1]
            # Cache rect only after a successful move below: caching
            # it beforehand would mark a failed move as current and
            # never retry while QEMU stays static.
            moved = True
            if first:
                # Establish Tk's initial size once, before any
                # click-through styling. Size only: Tk offsets are
                # edge-relative for negative values (secondary
                # monitors), so the Win32 move below sets the
                # absolute position. Guarded so a TclError here can
                # never skip the Win32 move that follows.
                try:
                    root.geometry(f"{width}x{height}")
                    root.update_idletasks()
                except Exception:
                    moved = False
                # A Win32 move issued before Tk has mapped the window
                # reports success but Tk then maps it at its managed
                # geometry (the +100+100 startup spot), stranding the
                # overlay there while the rect reads as cached-moved
                # (live-verified). Until viewable, leave moved False
                # so the next poll retries the move after mapping.
                try:
                    if not root.winfo_viewable():
                        moved = False
                except Exception:
                    moved = False
            # Afterwards move only via Win32 absolute coords: Tk
            # geometry changes stop taking effect once the layered
            # click-through styles are applied (SWP_FRAMECHANGED),
            # and Tk offsets are edge-relative for negative values
            # (secondary monitors). draw() re-sizes the canvas
            # explicitly, which keeps painting correct after
            # external moves.
            try:
                frame = int(str(root.wm_frame()), 0)
                moved = _set_window_pos(
                    frame, rect[0], rect[1], width, height,
                ) and moved
                if moved:
                    # Order-B read-back correction: if click-through
                    # styling was already applied when QEMU first
                    # appeared, SetWindowPos can land offset by the
                    # frame/client inset (+9,+4 live-verified). One
                    # correction for a small (<=32px/axis) measured
                    # offset, then cache only if left/top land within
                    # 2px; size alone is not gated here (left/top
                    # only) so a size-only mismatch still caches.
                    actual = _window_rect(frame)
                    if actual is None:
                        moved = False
                    elif actual[0] != rect[0] or actual[1] != rect[1]:
                        dx = rect[0] - actual[0]
                        dy = rect[1] - actual[1]
                        if abs(dx) <= 32 and abs(dy) <= 32:
                            moved = _set_window_pos(
                                frame, rect[0] + dx, rect[1] + dy,
                                width, height,
                            )
                            actual = (
                                _window_rect(frame) if moved else None
                            )
                        if (actual is None
                                or abs(rect[0] - actual[0]) > 2
                                or abs(rect[1] - actual[1]) > 2):
                            moved = False
            except Exception:
                moved = False
            if moved:
                state["rect"] = rect
            apply_click_through()
        return rect

    def poll():
        # Never let one bad frame kill tracking: log and reschedule.
        try:
            latest = None
            try:
                while True:
                    latest = stats_queue.get_nowait()
            except queue.Empty:
                pass
            if latest is not None:
                state["latest"] = latest
                if "error" not in latest:
                    frames_total = latest.get("frames_total", -1)
                    if frames_total != state["last_frames"]:
                        state["last_frames"] = frames_total
                        state["history"].append(
                            latest["changed_rate"]
                            if latest["ready"] else 0.0
                        )
                        state["history"] = state["history"][-120:]
                        if state["hwnd"] and latest["ready"]:
                            title_text = (
                                f"QEMU — FPS~{latest['changed_rate']:.1f} "
                                "(sampled, Zero Sail)"
                            )
                            # SetWindowTextW makes SDL redraw its
                            # title bar; skip when the displayed
                            # (1-decimal) value is unchanged.
                            if title_text != state["last_title"]:
                                state["last_title"] = title_text
                                set_window_title(
                                    state["hwnd"], title_text,
                                )
            rect = track()
            if rect:
                width, height = rect[2] - rect[0], rect[3] - rect[1]
            else:
                # No QEMU rect (not found yet/minimised): draw within
                # the overlay's actual window (800x600 at startup)
                # so panel-corner maths stays relative to the real
                # window instead of a synthetic 420x320 box that the
                # packed canvas cannot shrink into.
                width = root.winfo_width()
                height = root.winfo_height()
                if width <= 1 or height <= 1:
                    width, height = 420, 320
            # poll() runs at ~8 Hz but samples arrive at 1/interval
            # (2-4 Hz): redraw only when the stats token or the size
            # changed. A pure move needs no redraw (the canvas
            # content moves with the window). Saves ~half to ~3/4
            # of the delete-all/recreate canvas work per second.
            latest = state["latest"]
            if latest is None:
                token = None
            elif "error" in latest:
                token = latest["error"]
            else:
                token = latest.get("frames_total")
            drawn_key = (width, height, token)
            if drawn_key != state["drawn"]:
                state["drawn"] = drawn_key
                draw(width, height, latest)
        except Exception:
            traceback.print_exc()
        finally:
            # Increment/check here so a persistent track()/draw()
            # failure cannot block the periodic reapply (~2 s:
            # Tk/geometry churn can reset Win32 styles).
            state["polls"] += 1
            if state["polls"] % 17 == 0:
                try:
                    apply_click_through()
                except Exception:
                    traceback.print_exc()
        if not state["closed"]:
            root.after(120, poll)

    root.after(300, apply_click_through)
    poll()
    try:
        root.mainloop()
    except KeyboardInterrupt:
        pass
    finally:
        if not state["closed"]:
            state["closed"] = True
            restore_title()
            stop.set()
    return 0


def run_title_only(args, stats_queue, stop):
    """No-window FPS~ in the QEMU title bar; stats to stderr.

    Creates no Tk/panel window at all, so nothing can cover the
    QEMU window or intercept its input. Reuses the QMP sampler
    (worker) and --integrate's title text/capture/restore logic;
    the original title is restored on Ctrl-C/Esc-in-terminal,
    QMP error, or any other exit. Esc is read only from the
    launching terminal's stdin (when it is a TTY), never polled
    globally, so Esc inside the guest cannot stop the overlay.
    """
    print(
        "Zero Sail FPS overlay (title-only): no window; FPS~ to the "
        f"QEMU title bar, stats on stderr, cap {1.0 / args.interval:.2f}/s. "
        "Ctrl-C (or Esc in this terminal) to stop.",
        file=sys.stderr, flush=True,
    )
    try:
        import msvcrt
    except ImportError:
        msvcrt = None
    state = {"title_hwnd": None, "title0": None, "last_title": None,
             "last_find": 0.0}

    def restore_title():
        if state["title_hwnd"] and state["title0"] is not None:
            set_window_title(state["title_hwnd"], state["title0"])

    def track_window():
        # As in --integrate: capture this window's pristine title
        # (healing a stale FPS~ left by a killed overlay), restore
        # the previous window's title if QEMU was replaced, and
        # re-find at most once a second.
        now = time.monotonic()
        if state["last_find"] and now - state["last_find"] < 1.0:
            return
        state["last_find"] = now
        try:
            hwnd = find_qemu_window()
        except Exception:
            return
        if not hwnd or hwnd == state["title_hwnd"]:
            return
        if state["title_hwnd"] is not None and state["title0"] is not None:
            restore_title()
        state["title_hwnd"] = hwnd
        found_title = _window_title(hwnd)
        state["title0"] = (
            "QEMU" if "FPS~" in found_title else found_title
        )
        state["last_title"] = None
        print(
            f"title-only: QEMU title0={state['title0']!r}",
            file=sys.stderr, flush=True,
        )

    try:
        while not stop.is_set():
            if (msvcrt is not None and sys.stdin is not None
                    and sys.stdin.isatty() and msvcrt.kbhit()):
                key = msvcrt.getwch()
                if key == "\x1b":
                    print("title-only: Esc; restoring title",
                          file=sys.stderr, flush=True)
                    return 0
                if key == "\x03":
                    return 130
            track_window()
            try:
                latest = stats_queue.get(timeout=0.25)
            except queue.Empty:
                continue
            try:
                while True:
                    latest = stats_queue.get_nowait()
            except queue.Empty:
                pass
            if "error" in latest:
                print(f"error: {latest['error']}",
                      file=sys.stderr, flush=True)
                return 1
            print(format_stats(latest, args.interval),
                  file=sys.stderr, flush=True)
            if latest["ready"] and state["title_hwnd"]:
                title_text = (
                    f"QEMU — FPS~{latest['changed_rate']:.1f} "
                    "(sampled, Zero Sail)"
                )
                # Skip SetWindowTextW when 1-decimal text unchanged
                # (same de-dup as --integrate).
                if title_text != state["last_title"]:
                    state["last_title"] = title_text
                    set_window_title(state["title_hwnd"], title_text)
    except KeyboardInterrupt:
        stop.set()
        return 130
    finally:
        restore_title()
        stop.set()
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
    parser.add_argument("--title-only", action="store_true",
                        help="no window at all: log stats to stderr "
                             "and write live FPS~ into the QEMU window "
                             "title only (restored on exit)")
    parser.add_argument("--corner", default="top-right",
                        choices=["top-left", "top-right", "bottom-left",
                                 "bottom-right"],
                        help="initial overlay window corner "
                             "(default: top-right; drag it afterwards)")
    parser.add_argument("--alpha", type=float, default=1.0,
                        help="overlay window opacity, 0.05-1.0 "
                             "(default: 1.0; separate-window mode only)")
    parser.add_argument("--integrate", action="store_true",
                        help="transparent click-through graph panel "
                             "aligned to the QEMU window (also sets its "
                             "title to the live FPS~; Esc closes; hides "
                             "this process's console window by default "
                             "on Windows, like --hide-console)")
    parser.add_argument("--hide-console", action="store_true",
                        help="hide this process's console window "
                             "(Windows; default in --integrate mode, "
                             "no-op if already hidden; or launch with "
                             "pythonw)")
    parser.add_argument("--panel-width", type=int, default=384,
                        help="integrated panel width px, 260-1200 "
                             "(default: 384)")
    parser.add_argument("--panel-height", type=int, default=196,
                        help="integrated panel height px, 170-1200 "
                             "(default: 196; taller grows the graph)")
    parser.add_argument("--panel-corner", default="top-left",
                        choices=["top-left", "top-right", "bottom-left",
                                 "bottom-right"],
                        help="integrated panel corner inside the QEMU "
                             "window (default: top-left)")
    args = parser.parse_args(argv)

    if not 1 <= args.port <= 65535:
        parser.error("--port must be between 1 and 65535")
    if not math.isfinite(args.interval) or args.interval <= 0:
        parser.error("--interval must be positive and finite")
    if not math.isfinite(args.window_seconds) or args.window_seconds < 2:
        parser.error("--window-seconds must be finite and at least 2")
    if not math.isfinite(args.alpha) or not 0.05 <= args.alpha <= 1.0:
        parser.error("--alpha must be between 0.05 and 1.0")
    if not 260 <= args.panel_width <= 1200:
        parser.error("--panel-width must be between 260 and 1200")
    if not 170 <= args.panel_height <= 1200:
        parser.error("--panel-height must be between 170 and 1200")
    if args.title_only and (args.integrate or args.no_window):
        parser.error("--title-only cannot be combined with "
                     "--integrate or --no-window")
    # Integrated mode aligns the panel to the QEMU window, so the
    # console window would sit next to it for the whole run; hide it
    # by default there (before the worker thread and any Tk window
    # exist). Explicit --hide-console keeps working in the other
    # modes; hiding is idempotent, and --no-window (console stats) is
    # unchanged unless --integrate is also given (main dispatches
    # integrated mode first).
    if args.hide_console or args.integrate:
        _hide_console_window()

    stats_queue = queue.Queue()
    stop = threading.Event()
    thread = threading.Thread(
        target=worker, args=(args, stats_queue, stop), daemon=True
    )
    thread.start()
    if args.title_only:
        return run_title_only(args, stats_queue, stop)
    if args.integrate:
        return run_integrated(args, stats_queue, stop)
    if args.no_window:
        return run_console(args, stats_queue, stop)
    return run_gui(args, stats_queue, stop)


if __name__ == "__main__":
    sys.exit(main())
