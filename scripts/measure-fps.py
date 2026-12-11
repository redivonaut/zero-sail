#!/usr/bin/env python3
"""Estimate animated FPS by hashing a burst of QMP screendumps.

Why this exists: ``dumpsys gfxinfo`` is not a reliable FPS number for
this game. In a measured Bliss 16 / TCG run on 2026-12-11 (title /
LOADING), gfxinfo reported only 5 frames in its window (median frame
time 1000 ms, GPU 1 ms) on a ViewRootImpl with visibility=0 -- it
undercounts Unity's own surface, so its frame count measures an
Android submission surface, not how often the game renders. See
"Measuring FPS (and why gfxinfo lies here)" in docs/diagnostics.md.

Method: connect to QMP at 127.0.0.1 (default port 4444, the
supervisor's default qmp_port), negotiate ``qmp_capabilities``, then
repeatedly ``screendump`` (PNG first, PPM fallback -- the same
pattern as ``screendump`` in src/supervisor.rs) at ``--interval``
for ``--seconds``. Each saved frame's raw bytes are hashed with
SHA-256; changed hashes mean the picture changed between samples.

The headline estimate is distinct hashes / elapsed wall time. Treat
it as an optimistic sampled-frame rate, not a renderer-reported FPS
and not a strict upper bound when frames repeat between samples (see
the caveats printed in the summary block). This script never asks
QEMU to shut down: it
holds one QMP connection for the burst, then disconnects. Because
the connection is held for the whole window, run it between
supervisor operations (see "QMP notes" in docs/diagnostics.md), not
while a supervisor screendump/savevm is expected to land.

Usage:
    python scripts/measure-fps.py [--port 4444] [--seconds 30] [--interval 0.25] [--out DIR]
"""

import argparse
import hashlib
import json
import math
import socket
import sys
import time
from datetime import datetime
from pathlib import Path

HOST = "127.0.0.1"
CONNECT_TIMEOUT = 15.0  # seconds spent retrying the TCP connect
COMMAND_TIMEOUT = 30.0  # per-command socket timeout after connect
RETRY_SLEEP = 0.1


class QMPError(Exception):
    """A QMP-level failure: bad greeting, error reply, EOF, timeout."""


class QmpClient:
    """Minimal QMP client mirroring src/supervisor.rs.

    One JSON object per line; ``execute`` loops past async event
    messages until a ``return`` (success) or ``error`` object arrives.
    """

    def __init__(self, sock, greeting):
        self._sock = sock
        self._reader = sock.makefile("rb")
        self.greeting = greeting

    @classmethod
    def connect(cls, port):
        """Connect to 127.0.0.1:<port>, retrying for up to 15 s."""
        deadline = time.monotonic() + CONNECT_TIMEOUT
        last_error = None
        sock = None
        while sock is None:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise QMPError(
                    f"timed out connecting to QMP at {HOST}:{port} "
                    f"after {CONNECT_TIMEOUT:.0f}s (last error: {last_error})"
                )
            try:
                sock = socket.create_connection(
                    (HOST, port), timeout=min(remaining, 1.0)
                )
            except OSError as e:
                last_error = e
                time.sleep(RETRY_SLEEP)
        sock.settimeout(COMMAND_TIMEOUT)
        client = cls(sock, greeting={})
        try:
            greeting = client._read_message()
        except (QMPError, OSError, ValueError) as e:
            client.close()
            raise QMPError(f"could not read QMP greeting: {e}") from e
        if not isinstance(greeting, dict) or "QMP" not in greeting:
            client.close()
            raise QMPError(f"expected QMP greeting, got {greeting!r}")
        client.greeting = greeting
        return client

    def _read_message(self):
        line = self._reader.readline()
        if not line:
            raise QMPError("QMP connection closed")
        return json.loads(line.decode("utf-8"))

    def execute(self, command, arguments=None):
        """Run one QMP command, skipping async events.

        Returns the ``return`` value; raises QMPError on an ``error``
        reply, EOF, timeout, or malformed JSON.
        """
        payload = {"execute": command}
        if arguments is not None:
            payload["arguments"] = arguments
        try:
            self._sock.sendall((json.dumps(payload) + "\n").encode("utf-8"))
        except OSError as e:
            raise QMPError(f"QMP {command} failed: {e}") from e
        while True:
            try:
                msg = self._read_message()
            except QMPError:
                raise
            except (OSError, ValueError) as e:
                raise QMPError(f"QMP {command} failed: {e}") from e
            if not isinstance(msg, dict):
                continue
            if "event" in msg:
                continue
            if "return" in msg:
                return msg["return"]
            if "error" in msg:
                raise QMPError(f"QMP {command} failed: {msg['error']}")

    def close(self):
        try:
            self._reader.close()
        except Exception:
            pass
        try:
            self._sock.close()
        except Exception:
            pass

    def greeting_version(self):
        """QEMU ``major.minor.micro`` from the greeting, or "unknown"."""
        try:
            version = self.greeting["QMP"]["version"]["qemu"]
            return (
                f"{version['major']}.{version['minor']}.{version['micro']}"
            )
        except (KeyError, TypeError, ValueError):
            return "unknown"


def screendump_frame(client, png_path):
    """Capture one frame to png_path (PPM fallback, like the supervisor).

    Returns ``(path, format)`` where format is "png" or "ppm".
    Raises QMPError if both formats fail or produce no file.
    """
    errors = []
    try:
        client.execute(
            "screendump", {"filename": str(png_path), "format": "png"}
        )
        if png_path.is_file() and png_path.stat().st_size > 0:
            return png_path, "png"
        errors.append("png: QMP returned OK but no file was written")
    except QMPError as e:
        errors.append(f"png: {e}")
    ppm_path = png_path.with_suffix(".ppm")
    try:
        client.execute(
            "screendump", {"filename": str(ppm_path), "format": "ppm"}
        )
        if ppm_path.is_file() and ppm_path.stat().st_size > 0:
            return ppm_path, "ppm"
        errors.append("ppm: QMP returned OK but no file was written")
    except QMPError as e:
        errors.append(f"ppm: {e}")
    raise QMPError("screendump failed (" + "; ".join(errors) + ")")


def frame_filename(index, wall_dt, offset, suffix):
    """Index + wall-clock timestamp + elapsed offset, e.g. frame-0007-...png."""
    stem = (
        f"frame-{index:04d}-{wall_dt:%Y%m%dT%H%M%S}-t{offset:07.3f}s"
    )
    return f"{stem}.{suffix}"


def print_summary(
    *,
    started_wall,
    port,
    qemu_version,
    out_dir,
    seconds,
    interval,
    hashes,
    changed_count,
    elapsed,
    dump_durations,
    png_count,
    ppm_count,
    failure,
):
    frames = len(hashes)
    distinct = len(set(hashes))
    ratio = distinct / frames if frames else 0.0
    dump_total = sum(dump_durations)
    net_elapsed = elapsed - dump_total
    dump_fraction = dump_total / elapsed if elapsed > 0 else 0.0
    # If screendumps dominate the burst, elapsed-minus-dump-total is
    # only scheduling slack and the excl.-screendump figure explodes.
    # Suppress it rather than printing an absurd FPS.
    net_collapsed = frames <= 1 or net_elapsed <= 0 or dump_fraction >= 0.9
    fps_wall = distinct / elapsed if elapsed > 0 else 0.0
    fps_net = (
        distinct / net_elapsed
        if net_elapsed > 0 and not net_collapsed
        else 0.0
    )
    if net_collapsed:
        fps_net_text = (
            "not meaningful (denominator collapsed: "
            f"{net_elapsed:.3f}s excluding {dump_total:.3f}s of "
            f"screendump time in a {elapsed:.3f}s burst; "
            "lengthen --interval and rerun)"
        )
    else:
        fps_net_text = f"{fps_net:.2f}"
    mixed_formats = png_count > 0 and ppm_count > 0
    changed_fps = changed_count / elapsed if elapsed > 0 else 0.0
    sample_rate = frames / elapsed if elapsed > 0 else 0.0
    if dump_durations:
        dump_mean = dump_total / len(dump_durations)
        dump_min = min(dump_durations)
        dump_max = max(dump_durations)
    else:
        dump_mean = dump_min = dump_max = 0.0
    cap = 1.0 / interval if interval > 0 else 0.0

    lines = [
        "--- FPS measurement (scripts/measure-fps.py) ---",
        f"started (wall clock): {started_wall:%Y-%m-%d %H:%M:%S}",
        f"QMP: {HOST}:{port} (QEMU {qemu_version})",
        f"output dir: {out_dir}",
        (
            f"requested window: {seconds:.3f}s at {interval:.3f}s interval "
            f"(sampling cap ~{cap:.2f} samples/s)"
        ),
    ]
    if failure:
        lines.append(f"result: incomplete -- {failure}")
    lines += [
        f"frames captured: {frames}",
        f"distinct hashes: {distinct}",
        f"distinct-frame ratio: {ratio:.3f} ({distinct}/{frames})",
        f"frames differing from previous: {changed_count}",
        f"elapsed (first dump start to last dump end): {elapsed:.3f}s",
        (
            f"screendump time total: {dump_total:.3f}s over "
            f"{len(dump_durations)} dumps "
            f"(mean {dump_mean:.3f}s, min {dump_min:.3f}s, "
            f"max {dump_max:.3f}s)"
        ),
        (
            f"elapsed excluding screendump time: {net_elapsed:.3f}s "
            "(elapsed - screendump total; approximate)"
        ),
        f"effective sampling rate: {sample_rate:.2f} samples/s "
        "(frames / elapsed)",
        f"estimated animated FPS (distinct hashes / elapsed): {fps_wall:.2f}",
        (
            "estimated animated FPS excl. screendump time "
            f"(distinct / (elapsed - screendump total)): {fps_net_text}"
        ),
        (
            "consecutive-change FPS (frames differing from previous "
            f"/ elapsed): {changed_fps:.2f}"
        ),
        f"formats: {png_count} PNG, {ppm_count} PPM",
        "caveats:",
        "- Estimated animated FPS is an optimistic sampled-frame "
        "rate, not a renderer-reported FPS: every distinct sampled "
        "frame is counted as if it were a newly rendered frame. It "
        "is not a strict upper bound for repeating frames, whose "
        "repeats between samples are missed.",
        "- Identical consecutive hashes may mean a static scene OR "
        "rendering slower than the sampling interval "
        "(sub-frame-rate); this method cannot tell those apart.",
        "- Screendump itself pauses/occupies the guest briefly and "
        "takes time; per-dump durations are recorded above. Only "
        "part of a dump may pause the guest, so the "
        "excluding-screendump-time figure is an approximation."
        + (
            " In this burst screendump time dominated, so that "
            "figure is marked not meaningful above."
            if net_collapsed
            else ""
        ),
        f"- Sampling is capped at 1/interval (~{cap:.2f}/s): a "
        "distinct-frame ratio near 1.000 means the measurement is "
        "sampling-limited and the true animated rate may be higher.",
        "- Use on an animated screen (title/login); static and "
        "LOADING screens under-read. gfxinfo alone is not a "
        "reliable cross-check here (see docs/diagnostics.md).",
        "--- end FPS measurement ---",
    ]
    if mixed_formats:
        lines.insert(
            -1,
            "- Mixed PNG/PPM frames in this burst: hashes cover raw "
            "encoded bytes, so a format switch can look like a "
            "picture change even on a static screen; treat "
            "distinct/changed counts cautiously.",
        )
    print("\n".join(lines))


def main(argv=None):
    parser = argparse.ArgumentParser(
        description=(
            "Estimate animated FPS from a burst of QMP screendumps: "
            "hash each frame (SHA-256 of the raw file bytes) and "
            "report distinct hashes over elapsed time. The result "
            "is an optimistic sampled-frame estimate, not a "
            "renderer-reported FPS; gfxinfo undercounts Unity's "
            "own surface here."
        ),
        epilog=(
            "Example: python scripts/measure-fps.py "
            "--seconds 30 --interval 0.25 (hold on an animated "
            "title/login screen; connects to QMP at 127.0.0.1, "
            "never shuts QEMU down, disconnects when done)."
        ),
    )
    parser.add_argument(
        "--port",
        type=int,
        default=4444,
        help="QMP TCP port on 127.0.0.1 (default: 4444)",
    )
    parser.add_argument(
        "--seconds",
        type=float,
        default=30.0,
        help="measurement window in seconds (default: 30)",
    )
    parser.add_argument(
        "--interval",
        type=float,
        default=0.25,
        help=(
            "target seconds between screendump starts "
            "(default: 0.25; sampling cap is 1/interval)"
        ),
    )
    parser.add_argument(
        "--out",
        type=Path,
        default=Path("images/fps-burst"),
        help="directory for saved frames (default: images/fps-burst)",
    )
    args = parser.parse_args(argv)

    if not 1 <= args.port <= 65535:
        parser.error("--port must be between 1 and 65535")
    if not math.isfinite(args.seconds) or args.seconds <= 0:
        parser.error("--seconds must be > 0 and finite")
    if not math.isfinite(args.interval) or args.interval <= 0:
        parser.error("--interval must be > 0 and finite")

    started_wall = datetime.now()
    client = None
    try:
        client = QmpClient.connect(args.port)
        client.execute("qmp_capabilities")
        args.out.mkdir(parents=True, exist_ok=True)
    except (QMPError, OSError) as e:
        print(f"error: QMP connect/negotiate failed: {e}", file=sys.stderr)
        if client is not None:
            client.close()
        return 1
    # Absolute path for the QMP filename: QEMU's working directory
    # need not be this script's (same reason the supervisor does this).
    out_dir = args.out.resolve()
    qemu_version = client.greeting_version()

    hashes = []
    dump_durations = []
    png_count = 0
    ppm_count = 0
    changed_count = 0
    previous_hash = None
    failure = None
    interrupted = False
    first_start = None
    last_end = None

    try:
        burst_start = time.monotonic()
        deadline = burst_start + args.seconds
        index = 0
        while True:
            frame_start = time.monotonic()
            if index > 0 and frame_start >= deadline:
                break
            if first_start is None:
                first_start = frame_start
            offset = frame_start - burst_start
            png_path = out_dir / frame_filename(
                index, datetime.now(), offset, "png"
            )
            dump_start = time.monotonic()
            try:
                path, fmt = screendump_frame(client, png_path)
            except QMPError as e:
                failure = f"screendump failed at frame {index}: {e}"
                break
            dump_end = time.monotonic()
            dump_duration = dump_end - dump_start
            last_end = dump_end
            dump_durations.append(dump_duration)
            if fmt == "png":
                png_count += 1
            else:
                ppm_count += 1
            try:
                digest = hashlib.sha256(path.read_bytes()).hexdigest()
            except OSError as e:
                failure = f"could not read captured frame {path}: {e}"
                break
            changed = previous_hash is not None and digest != previous_hash
            if changed:
                changed_count += 1
            hashes.append(digest)
            previous_hash = digest
            changed_label = (
                "n/a (first)" if index == 0 else ("yes" if changed else "no")
            )
            print(
                f"frame {index:04d} t={offset:7.3f}s "
                f"changed={changed_label} sha256={digest[:12]}... "
                f"dump={dump_duration:.3f}s {path.name} ({path.stat().st_size} bytes)",
                flush=True,
            )
            index += 1
            # Wait until the next scheduled start (capped at the
            # deadline); if this dump overran its slot, go at once.
            now = time.monotonic()
            wait_until = min(burst_start + index * args.interval, deadline)
            if wait_until > now:
                time.sleep(wait_until - now)
    except KeyboardInterrupt:
        failure = "interrupted (KeyboardInterrupt)"
        interrupted = True
    finally:
        client.close()

    elapsed = 0.0
    if first_start is not None and last_end is not None:
        elapsed = last_end - first_start

    if hashes:
        print_summary(
            started_wall=started_wall,
            port=args.port,
            qemu_version=qemu_version,
            out_dir=out_dir,
            seconds=args.seconds,
            interval=args.interval,
            hashes=hashes,
            changed_count=changed_count,
            elapsed=elapsed,
            dump_durations=dump_durations,
            png_count=png_count,
            ppm_count=ppm_count,
            failure=failure,
        )
    if failure:
        print(f"error: {failure}", file=sys.stderr)
        return 130 if interrupted else 1
    return 0 if hashes else 1


if __name__ == "__main__":
    sys.exit(main())
