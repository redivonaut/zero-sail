#!/usr/bin/env python3
"""Poll adb until a guest reports ``sys.boot_completed=1`` (stdlib only).

Used during the cold-boot experiments in ``docs/optimization.md``:
start this watcher in one terminal *just before launching QEMU* in
another, because elapsed time is measured from this script's start —
there is no later re-basing to the instant QEMU actually spawns.
The supervisor's own ``waited Xs`` summary is stamped at spawn, so the
two clocks differ by whatever startup offset precedes the spawn; record
both.

Usage:
    python scripts/watch-boot.py [--addr 127.0.0.1:5555]
                                 [--interval 5] [--adb PATH]
                                 [--timeout 900]

Behaviour: one ``adb connect <addr>`` attempt at start (failure is
ignored — the guest is usually not up yet), then poll
``adb -s <addr> shell getprop sys.boot_completed`` every
``--interval`` seconds. A failed poll retries ``adb connect`` before
the next poll, so a failed pre-boot connect cannot strand the watcher;
the supervisor's own boot wait does the same connect-then-getprop per
attempt. Timestamped lines are printed for the first time adbd answers
any shell command (the getprop poll itself succeeding, even while the
property is still empty) and for the first ``boot_completed=1``.

Exit codes: 0 once ``boot_completed=1`` is observed; 2 when
``--timeout`` (default 900 s) elapses first; 1 when adb cannot be
found; 130 on Ctrl-C. Argument validation errors also exit 2
(argparse). No third-party dependencies.
"""

import argparse
import math
import shutil
import subprocess
import sys
import time
from datetime import datetime


def _flatten(text: str) -> str:
    return " ".join(text.split())


def _log(start: float, message: str) -> None:
    stamp = datetime.now().astimezone().isoformat(timespec="seconds")
    print(f"{stamp} elapsed={time.monotonic() - start:.1f}s {message}", flush=True)


def _run_adb(adb: str, args: list[str], timeout: float) -> tuple[int | None, str, str]:
    """Run one adb command; return (returncode, stdout, stderr) flattened.

    A subprocess timeout or OS error yields returncode None rather than
    raising, so polling can simply continue.
    """
    try:
        proc = subprocess.run(
            [adb, *args],
            capture_output=True,
            text=True,
            errors="replace",
            timeout=timeout,
        )
    except subprocess.TimeoutExpired:
        return None, "", "timed out"
    except OSError as exc:
        return None, "", str(exc)
    return proc.returncode, _flatten(proc.stdout), _flatten(proc.stderr)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--addr",
        default="127.0.0.1:5555",
        help="adb address of the guest (default: %(default)s)",
    )
    parser.add_argument(
        "--interval",
        type=float,
        default=5.0,
        help="seconds between getprop polls (default: %(default)s)",
    )
    parser.add_argument(
        "--adb",
        default=None,
        help="path to the adb binary (default: adb on PATH)",
    )
    parser.add_argument(
        "--timeout",
        type=float,
        default=900.0,
        help="overall timeout in seconds; exit 2 if it elapses "
        "before boot_completed=1 (default: %(default)s)",
    )
    args = parser.parse_args()
    if not math.isfinite(args.interval) or args.interval <= 0:
        parser.error("--interval must be positive and finite")
    if not math.isfinite(args.timeout) or args.timeout <= 0:
        parser.error("--timeout must be positive and finite")

    # Elapsed times below are measured from here, i.e. from script
    # start: start the watcher just before launching QEMU.
    start = time.monotonic()

    adb = args.adb if args.adb is not None else shutil.which("adb")
    if adb is None or shutil.which(adb) is None:
        print(
            "error: adb not found (put platform-tools on PATH or pass "
            "--adb PATH)",
            file=sys.stderr,
        )
        return 1

    _log(
        start,
        f"watching {args.addr} every {args.interval:g}s, "
        f"timeout {args.timeout:g}s (elapsed measured from script start)",
    )

    # One connect attempt at start; ignore failure (guest not up yet).
    rc, out, err = _run_adb(adb, ["connect", args.addr], timeout=5.0)
    _log(start, f"adb connect {args.addr} at start: rc={rc} {out or err}".strip())

    adbd_seen = False
    while True:
        if time.monotonic() - start >= args.timeout:
            _log(start, f"timeout: no boot_completed=1 within {args.timeout:g}s")
            return 2

        rc, out, err = _run_adb(
            adb,
            ["-s", args.addr, "shell", "getprop", "sys.boot_completed"],
            timeout=5.0,
        )
        # adb prints its own errors ("error: device ... not found") to
        # stderr with a non-zero exit on most builds; guard the rc=0
        # case too so an error string is never read as a shell answer.
        answered = (
            rc == 0
            and not out.startswith(("error:", "adb:"))
            and not err.startswith(("error:", "adb:"))
        )
        if answered:
            value = out.split()[0] if out.split() else ""
            if not adbd_seen:
                adbd_seen = True
                _log(
                    start,
                    "adbd answered shell command: getprop "
                    f"sys.boot_completed={value!r} (first answer)",
                )
            if value == "1":
                _log(start, "boot_completed=1")
                return 0
        else:
            # Reconnect before the next poll so a failed pre-boot
            # connect does not strand the watcher; ignore failure.
            _run_adb(adb, ["connect", args.addr], timeout=5.0)

        remaining = args.timeout - (time.monotonic() - start)
        if remaining > 0:
            time.sleep(min(args.interval, remaining))


if __name__ == "__main__":
    try:
        sys.exit(main())
    except KeyboardInterrupt:
        sys.exit(130)
