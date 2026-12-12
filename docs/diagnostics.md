# Diagnostics

A runbook for capturing evidence from a Zero Sail guest run: what
`fgo-test` already captures automatically, what to capture by hand
over adb, and how to build the in-guest diagnostic tools. Recorded
failure signatures and their causes stay in
[troubleshooting.md](troubleshooting.md) and
[README Phase 4 results](../README.md#phase-4-results-so-far); this
page is about *how to capture*, not re-explaining results. Frame
naming below is from `run_fgo_test`/`capture_smaps` in
`src/supervisor.rs`.

## Automatic captures in `fgo-test`

Everything below is best-effort: a failed capture is recorded in the
step log, it does not abort the run. Outputs land in the screendump
dir (default `images/fgo-test/`; see
[user-guide.md outputs](user-guide.md#8-where-outputs-go)).

- **Screendumps (QMP).** Timed/phase frames: `fgo-launch-6s.png`,
  `fgo-launch-12s.png`, `fgo-launch-20s.png`, `fgo-launch-45s.png`
  after launch; `fgo-drive-*.png` after each drive tap and
  `fgo-late-*.png` per late round (see
  [frame naming](#run-outputs-and-frame-file-naming)). PNG is tried
  first, PPM as fallback. A boot failure writes `fgo-boot-fail.png`;
  an install failure writes `fgo-install-fail.png`.
- **Logcat dump.** Before launch the harness enlarges the logcat
  buffers (main/system/crash/events/radio to 16M) and clears them,
  so the post-launch dump covers the game's whole lifetime. It then
  runs `adb logcat -d`, writes the full dump to `fgo-logcat.txt`,
  and prints filtered highlights into the step log. Capture happens
  on the install-failure exit and at the end of a normal run.
- **smaps / maps snapshots.** `capture_smaps` resolves the game pid
  (`pidof com.aniplex.fategrandorder`), then records the
  `VmSize|VmRSS|VmData|VmStk|Threads` lines from
  `/proc/<pid>/status`, the first 20 lines of `/proc/<pid>/smaps_rollup`,
  and the full `/proc/<pid>/maps`, into `fgo-smaps-<label>.txt` and
  `fgo-maps-<label>.txt`. Labels used: `45s`, each `drive<N>`, and
  each `late<N>`. Needs adb root (or a permissive guest) for a
  game-uid process; permission denials are recorded in the files,
  not fatal. The harness tries `adb root` after boot and reconnects
  either way.
- **In-guest PC sampling, stall snapshots and strace
  (Android-x86 only).** These run only when the serial console shell
  answered (`serial_diag_sent`, which README notes exists only on
  Android-x86 9 — Bliss has no console shell, while the core
  install/launch/drive flow works on all guests):
  - **PC sampler:** pushes `pcdump` from `images/strace-guest/` into
    the guest, runs it against the game pid (`pcdump <pid> 16 150`
    via the serial shell), and pulls the result to `fgo-pc.txt`
    (it also tries to pull the translator libs for host-side
    symbolization).
  - **Stall snapshots:** a root shell script records per-thread
    comm/state/wchan, kernel stacks for likely-native threads,
    socket fd→inode→`/proc/net/tcp` state, CPU/time and game-data
    sizes; pulled to `fgo-stall-snapshot.txt`, repeated late as
    `fgo-stall-snapshot2.txt`.
  - **Network strace:** when `images/strace-guest/strace` and its
    musl loader are present, a ~30 s follow-forks trace filtered to
    network syscalls (`-e trace=network`), pulled to
    `fgo-strace.txt`.
- **Tombstone.** At the end, the newest
  `/storage/emulated/0/Android/data/com.aniplex.fategrandorder/files/tombstone_*`
  is pulled to `tombstone_00.txt` if present (full register/backtrace
  evidence beyond logcat's abbreviated CRASH lines).
- **Step-log evidence.** The console report itself carries package
  info, guest-audio sample-rate lines, immersive-seeding
  verification, foreground-activity dumps (`mCurrentFocus` /
  `mResumedActivity`), `/data` usage and connectivity lines — often
  the fastest classification hint before opening any file.

Gating summary and tooling pointers:
[troubleshooting.md diagnostic tooling](troubleshooting.md#diagnostic-tooling-pointers).

## Manual captures over adb

The supervisor talks to the guest as `adb -s 127.0.0.1:<port>`; the
default forwarded port is **5555** (`--adb-port` overrides it). The
commands below use 5555 — substitute your port if you changed it.
Run them while a guest is up (for example during a `--window` run).

### Screencap (binary-safe on Windows)

Capture a PNG straight to a host file, byte-for-byte:

```powershell
cmd.exe /c "adb -s 127.0.0.1:5555 exec-out screencap -p > images\fgo-test\manual.png"
```

The general form is
`cmd.exe /c "adb -s 127.0.0.1:<port> exec-out screencap -p > file.png"`.
Do **not** use a plain PowerShell `>` redirect for this: it
corrupts the binary PNG. Routing the
redirect through `cmd.exe` keeps the bytes untouched. (The
supervisor's own QMP screendumps do not have this problem — QEMU
writes the file directly.)

### Logcat dump

```powershell
adb -s 127.0.0.1:5555 logcat -d > images\fgo-test\manual-logcat.txt
```

`-d` dumps and exits — the same capture the harness writes to
`fgo-logcat.txt` automatically. This is text output, so a normal
shell redirect is fine here.

### Root smaps and maps

The game process is not readable from the unprivileged adb shell
domain; escalate first. The harness's sequence is `adb root`, answer
poll, reconnect (root restarts adbd; since `f1b8c12`), and this is the manual equivalent:

```powershell
adb -s 127.0.0.1:5555 shell pidof com.aniplex.fategrandorder
adb -s 127.0.0.1:5555 root
adb -s 127.0.0.1:5555 connect 127.0.0.1:5555
adb -s 127.0.0.1:5555 shell cat /proc/<pid>/smaps
```

Substitute the pid printed by the first command (re-check it after
`adb root` if the game restarted). The automatic capture records
the `VmSize`/`VmRSS` status lines, the head of `smaps_rollup`, and
full `maps` instead of the full `smaps`; reading the full `smaps`
by hand complements it. On a production adbd that refuses root, the
shell stays unprivileged and `/proc/<pid>/smaps` reads will be
denied — that denial is itself diagnostic (see the
[VA-exhaustion signature](troubleshooting.md#32-bit-va-exhaustion-signature-malloc16777240)).

### `gfxinfo` and frame-time readings

```powershell
adb -s 127.0.0.1:5555 shell dumpsys gfxinfo com.aniplex.fategrandorder
```

Read the frame count and frame-time percentiles/median it reports
with this caveat: **loading-screen and static-screen numbers are
not gameplay FPS.** The measured example behind
[faq.md](faq.md#why-is-tcg-so-slow-what-fps-should-i-expect):
during loading screens, `gfxinfo` showed **5 frames with a median
frame time of 1000 ms** — that measures how often those screens
submit frames, not how gameplay would render. The opening
disclaimer is likewise a static screen (identical frames over
12 s–45 s in the harness's own observations), so a near-zero frame
rate there says nothing about in-game performance either. 60 fps
is not a target on this stack; see the FAQ for the slow-TCG context.

## Building the in-guest diagnostics

Two pieces, both documented in `scripts/prepare-strace-guest.py`'s
docstring: the script fetches the Alpine tools, and `pcdump` is
built from `tools/pcdump` as a static musl binary because (per that
docstring) `eu-stack`'s per-tid `PTRACE_ATTACH` is denied in the
guest shell domain, so `pcdump` is the working sampler — SEIZE-based,
no signals, because SIGQUIT dumps crash under Houdini. Background:
[troubleshooting.md diagnostic tooling pointers](troubleshooting.md#diagnostic-tooling-pointers).

### Fetch the Alpine tools

```bash
python scripts/prepare-strace-guest.py
```

Downloads Alpine x86_64 packages (musl binaries + shared libs) into
`images/strace-guest/` (gitignored): `strace` (+ musl loader/libc,
elfutils libdw/libelf/libasm, zlib, xz, libbz2, libzstd, musl-fts)
for network/syscall tracing of the game, and `eu-stack` (+
libstdc++/libgcc_s) for userspace stack samples. The script reuses
the APK helpers from `scripts/prepare-linux-smoke.py` and caches APKs
in `images/cache/`.

### Build `pcdump`

Exactly as documented in the preparation script's docstring
(POSIX shell form, run from the repo root):

```bash
rustup target add x86_64-unknown-linux-musl
cd tools/pcdump && cargo build --release --target x86_64-unknown-linux-musl
cp target/x86_64-unknown-linux-musl/release/pcdump ../../images/strace-guest/
```

That places the static musl binary next to the fetched tools, where
`fgo-test` looks for it (it pushes `pcdump` into the guest fresh
every run, so a rebuilt binary takes effect on the next run). The
tool's own usage, from `tools/pcdump/src/main.rs`:

```text
pcdump <pid> [samples] [delay_ms]
```

It targets the leader thread plus every thread whose comm is
`UnityMain` (highest utime first), prints `/proc/<pid>/maps` first
for host-side symbolization, and samples RIP/SP/BP plus raw stack
via ptrace SEIZE/INTERRUPT/GETREGS. The harness invokes it as
`pcdump <pid> 16 150` over the serial shell.

## Run outputs and frame-file naming

Screendump frames in the screendump dir (default `images/fgo-test/`):

| File | Phase |
|---|---|
| `fgo-boot-fail.png` | Android did not reach `sys.boot_completed=1` before the boot timeout; run aborted before install |
| `fgo-install-fail.png` | `adb install-multiple` did not report Success (or `pm path` was empty); splits did not install |
| `fgo-launch-6s.png`, `fgo-launch-12s.png`, `fgo-launch-20s.png`, `fgo-launch-45s.png` | Timed captures after launch (monkey), before any drive taps. A game that renders briefly then crashes under its ARM bridge is caught here, which is why the first frames are this early |
| `fgo-drive-0.png` | Only if the immersive-mode confirmation was still up after 4 dismiss tap attempts |
| `fgo-drive-1.png` … `fgo-drive-5.png` | After each fixed drive tap: centre (advance splash), centre again, data-update START (right button, ~(0.64, 0.71)), centre, centre — with a screendump (and smaps) after each |
| `fgo-late-1.png` … `fgo-late-<rounds>.png` | Late-observation rounds (default `--rounds 8`): wait, tap (alternating centre / data-update START so late dialogs on slow guests still get tapped), wait, screendump + smaps. On TCG use many rounds |

Companion captures in the same dir: `fgo-logcat.txt`;
`fgo-smaps-<label>.txt` / `fgo-maps-<label>.txt` with labels `45s`,
`drive1`…`drive5`, `late1`…`late<rounds>`; and, on Android-x86 when
the serial-gated diagnostics run, `fgo-pc.txt`,
`fgo-stall-snapshot.txt`, `fgo-stall-snapshot2.txt`, `fgo-strace.txt`
(plus possibly pulled translator libs), and `tombstone_00.txt` when
the game crashed. `boot-android` separately writes its PASS
screendump to `images/android-boot.png` by default. Companion files in the default
`images/fgo-test/` are overwritten every run too — `fgo-logcat.txt`, `fgo-smaps-*.txt`,
and `fgo-maps-*.txt` included (so README's "2.2 GiB mapped at the Android-x86 stall
point" has no surviving artifact); use a separate `--screendump-dir` per
experiment/guest when prior captures must survive.

## Serial log caveats

- Default path `images/android-boot.log`, shared by `boot-android`
  and `fgo-test`. It is **removed at session start, so each run
  overwrites the previous run's log** — copy it aside before a
  rerun if you need the old one. (The data-disk formatter uses its
  own `images/format-data.log`, also removed before its run.)
- Output is the guest console as mirrored over the serial socket
  (default port 7777), including anything the harness types into a
  guest root shell.
- **Bliss guests have no console shell**, so there is no serial-root
  channel on them: the serial diag batch is never sent, the
  strace/PC/stall-snapshot diagnostics are skipped, and the serial
  log holds only whatever the guest kernel/console prints, not
  shell interaction. The core install/launch/drive flow works on
  all guests regardless. See
  [troubleshooting.md serial gating](troubleshooting.md#diagnostic-tooling-pointers)
  and [architecture.md driving the guest](architecture.md#driving-the-guest).

## QMP notes

Supervisor QMP lives at `127.0.0.1:4444` (default `qmp_port`) and is
**short-lived per operation**: each screendump, snapshot save and
powerdown makes a fresh connection, negotiates `qmp_capabilities`,
issues one command, and disconnects. An external, short-lived QMP
client following the same connect → capabilities → command pattern
can therefore issue its own `screendump` or `savevm` (the checkpoint
trick behind [snapshots.md](snapshots.md)) **between** supervisor
calls — e.g. while the supervisor is waiting out a long round.

The risk is collision: an external command issued while the
supervisor's own screendump, `savevm`, powerdown or quit is in
progress can interfere with it (concurrent monitor commands are not
serialized for you, and `savevm` pauses the guest while it writes
multi-GiB state). Only connect between supervisor operations, keep
the external session short-lived, and disconnect promptly; never
race a supervisor screendump you can see landing in `fgo-test/`.

Under a VirGL/GL display QMP `screendump` is not a reliable frame
source: under headless `egl-headless,gl=on` + GL scanout it returns
`no surface` deterministically, and windowed `sdl,gl=on`
(optimization.md P4) may show black frames. Do not judge frames or
FPS hashes from QMP there. Since `5269df8` the supervisor
automatically falls back to a loopback VNC/RFB screendump for
headless GL (unless `--vnc-port 0` disables it); `adb screencap`
(see [Manual captures](#manual-captures-over-adb)) remains the
independent cross-check. Research finding 2026-12-11; since
`97cc990` headless GL devices automatically use `-display
egl-headless,gl=on` (`-display none` fails virtio-gpu-gl realize),
so `--vga-device` can emit GL devices in both windowed and headless
shapes.

## Measuring FPS (and why gfxinfo lies here)

The short version of the caveat is in
[gfxinfo and frame-time readings](#gfxinfo-and-frame-time-readings)
above; here is the measured form of it, plus the repeatable
alternative. On 2026-12-11, on the Bliss 16 TCG run at the
title/LOADING screens, `dumpsys gfxinfo` reported only **5 frames**
in its window (**median 1000 ms** frame time, GPU 1 ms) on a
`ViewRootImpl` with `visibility=0`. That surface undercounts
Unity's own surface, so gfxinfo alone is **not** a reliable FPS
number for this game: it can report a near-zero submission count
for a window whose screen (see below) visibly animates.

### Frame-hash burst (`scripts/measure-fps.py`)

```bash
python scripts/measure-fps.py --seconds 30 --interval 0.25
```

Defaults: `--port 4444`, `--seconds 30`, `--interval 0.25`,
`--out images/fps-burst`. The script (stdlib-only) holds one QMP
connection to `127.0.0.1:<port>` for the burst, negotiates
`qmp_capabilities`, then repeatedly issues `screendump` (PNG
first, PPM fallback — the supervisor's format order; unlike the
supervisor, this script holds one QMP connection for the whole
burst) at `--interval`
for the window. It never sends a QMP quit/shutdown command; it
disconnects when done. Because the connection is held for the
whole burst, run it between supervisor operations, per the
[QMP notes](#qmp-notes) above — not while a supervisor
screendump or snapshot is expected to land. Each frame is saved
as `frame-<index>-<timestamp>-t<elapsed>s.png` (`.ppm` on the
fallback path) and hashed with SHA-256 over its raw bytes; a
per-frame line reports whether the hash changed from the
previous frame and how long that dump took.

The closing summary block (pasteable into docs/PRs) reports:

- **frames captured**, **distinct hashes**, and the
  **distinct-frame ratio** (distinct / frames captured);
- **frames differing from previous** (changed consecutive pairs);
- **elapsed** (first dump start to last dump end), the
  **screendump time total** (mean/min/max per dump), **elapsed
  excluding screendump time** (elapsed minus that total), and the
  **effective sampling rate** (frames / elapsed);
- **estimated animated FPS** = distinct hashes / elapsed, plus
  the same figure excluding screendump time, and a
  **consecutive-change FPS**.

How to read it:

- The distinct-frame FPS is an **optimistic sampled-frame
  rate**, not a renderer-reported number: every distinct sampled
  frame is counted as if it were a newly rendered frame. It is
  not a strict upper bound for repeating frames, whose repeats
  between samples are missed. It is also sampling-capped at
  1/interval (~4 samples/s at the default 0.25 s), so a
  distinct-frame ratio near 1.000 means the measurement
  saturated — shorten `--interval` and rerun before comparing
  (unless per-dump durations already exceed the interval, in
  which case the burst is dump-bound and shortening will not
  help; the printed effective sampling rate is the honest cap).
- Identical consecutive hashes are ambiguous: they may mean a
  static scene, or rendering slower than the sampling interval
  (sub-frame-rate). This method cannot tell those apart.
- A screendump pauses/occupies the guest briefly and takes time
  itself, which is why per-dump durations are recorded. The
  headline FPS uses wall-clock elapsed; the
  excluding-screendump-time figure subtracts the summed dump
  durations, but only part of a dump may pause the guest, so
  treat that subtraction as an approximation. If screendump time
  dominates the burst (≥90% of elapsed, or a one-frame burst),
  the script marks that figure "not meaningful" instead of
  printing an inflated number. A burst mixing PNG and PPM frames
  also gets a caution: hashes cover raw encoded bytes, so a
  format switch can look like a picture change.
- Valid targets are animated screens: the title screen (drifting
  diamond particles over a cloud background) and login, if
  reached. Static screens under-read — the LOADING spinner has
  only a few states, and the opening disclaimer is static — so a
  near-zero estimate there says nothing about rendering speed.

### Live overlay (`scripts/fps-overlay.py`)

For watching while a guest runs, `fps-overlay.py` uses the same
screendump-hash method continuously and shows it in a small
always-on-top window (top-right corner by default; `--corner` and
`--alpha` adjust placement/opacity, `--no-window` prints console
lines instead):

```bash
python scripts/fps-overlay.py --interval 0.5
```

The big number is the sampled frame-change rate over a sliding
window (`--window-seconds`, default 10 s); the detail lines add the
distinct-hash rate/ratio, effective sampling rate vs cap, mean/max
screendump durations, PNG/PPM counts, failures, and QMP guest
status (so a guest paused by an external `savevm` is visible). Drag
the window over the QEMU SDL window (`--window`) and watch it there.
It is a host-side window, not text drawn inside the guest
framebuffer, and like `measure-fps.py` it never quits QEMU — closing
it or Ctrl-C only disconnects. Frequent dumps contend with
supervisor QMP operations, so prefer `--interval 0.5` during long
supervisor runs and run bursts between supervisor operations when
you need undisturbed timings.

With `--integrate`, the overlay instead aligns a transparent,
click-through graph panel exactly to the QEMU window (tracking it
as it moves/resizes) and also writes the live FPS~ into the QEMU
window title (restored on close; Esc closes the panel):

```bash
python scripts/fps-overlay.py --integrate --interval 0.5
```

The panel shows the big sampled-FPS number, status/samples,
distinct/sampling/dump analytics, and a frame-change history
graph with the sampling-cap line. It is a host window matched to
QEMU’s rect — clicks and title-bar drags pass through to QEMU —
not pixels drawn into the guest framebuffer. Add `--hide-console`
(Windows) to hide the process console window, or launch with
`pythonw` instead of `python`.

### Title-screen FPS method: SF `--latency` + thread census (2026-12-11)

Measure on an **animated** screen (title art, not LOADING/disclaimer), untouched; use a ≥60 s hold for a sustained claim.

- **BLAST layer name:** list layers and query the game's `SurfaceView[com.aniplex.fategrandorder/…](BLAST)#0` layer via `dumpsys SurfaceFlinger --latency '<BLAST layer>'` — the similarly named `ActivityRecordInputSink …` layer returns all-zero rows and measures nothing.
- **Ring-buffer caveat:** `--latency` keeps only the last 127 presented frames (~4 s at 30 fps), so its median present interval is a final-window number, not a 60 s sustained FPS. Discard zero timestamps, the first interval, and intervals >1000 ms (scene-cut/stale-ring mixing); corroborate sustained claims with a `--timestats` window over the hold, or word the claim as the final-window median.
- **Supervisor taps straddle title:** drive/late taps fire on timers during a hold; a tap landing mid-measurement makes the window scene-mixed — discard and rerun, unless A/B screencaps prove title throughout.
- **Thread census:** sample per-thread `comm`+`stat` ~20 s apart and delta utime+stime (fields 14/15, after the last `)`):

    pid=$(pidof com.aniplex.fategrandorder); for d in /proc/$pid/task/*; do echo "== $(basename $d) $(cat $d/comm)"; cat $d/stat; done

  Write braced `${12}`-style field forms in the guest shell, never bare `$12` (`$12` expands as `${1}2`); divide tick deltas by `USER_HZ` (probe `getconf CLK_TCK`, else state the assumed 100) and elapsed seconds for cores/thread.
- **Clean-segment check (2026-12-11 r4, Bliss 15 arm64 WHPX, untapped `--hold-open` dwell):** title (SF `--latency` BLAST layer, tail-40, 127/127 valid) median 32.711 ms = **30.57 FPS**, period identical; census 1.454 cores total, UnityMain 0.415. Battle dwell: median **30.57 FPS col2 / 28.65 col3**, period ~28.4 FPS; census 2.711 cores total, UnityMain 0.729. Ring-window/tail numbers, not by themselves sustained-FPS claims.
- **Tail-slice bug found+fixed (r4 measurement script):** a PowerShell `..` precedence bug in the tail slice was fixed by computing `$tailStart`/`$tailEnd` first (`$allRows[$tailStart..$tailEnd]`); pre-fix tail slices should be recomputed, not quoted.
- **Attack-animation FPS (2026-12-11 evening, Bliss 15 arm64 WHPX):** SF `--latency` BLAST tail-40, window proven by pre/post screencaps (card-burst → 3rd Attack Arts) + enemy HP delta. r5 period-avg **8.83 FPS (113.2 ms)** / tail-median 13.10 FPS (76.3 ms) / full-window median 18.3 FPS; r6 same-session baseline anim@800 period 7.34 FPS (136.2 ms) / median 11.46 FPS (87.2 ms). Zero frames ≤20 ms in the animation window (never exceeds the cap during combat); dwell stays 30.57 FPS. Interpretation: raster/CPU-bound during effects, not vsync-cap-bound.
- **Mid-battle `wm size` downscale lesson (2026-12-11 evening):** `wm size 640x480` set mid-battle only letterboxed — the Unity surface does not resize live (system restart-app toast) — so that attempt is invalid as a raster test. Correct method (**TODO**): set the size before app launch, then measure.
- **TailRows param-collision note (2026-12-11 evening):** a `$tailRows` parameter collision in the temp `measure_fps` script was fixed live (temp script only, distinct from the r4 `..` bug above); any pre-fix tail slices from that script should be recomputed, not quoted.

### What to expect

Set expectations from the stack, not from the number: Bliss 16's
arm64 workload is translated by `ndk_translation` and then
emulated by TCG (QEMU software emulation), so **60 fps is not a
target** (see [faq.md](faq.md#why-is-tcg-so-slow-what-fps-should-i-expect)).
Compare configurations relatively — same screen, window,
interval, and guest configuration — by distinct-FPS/distinct
ratio together with LOADING minutes (how long loading takes),
not by absolute FPS. A config that doubles the distinct-frame
rate and halves LOADING time is a real improvement even if both
absolute numbers are far from 60.

## See also

- [Troubleshooting](troubleshooting.md) — symptom → cause → fix/diagnostic.
- [Architecture](architecture.md) — QMP/serial/adb driving, where outputs land.
- [User guide](user-guide.md) — first run, screens you will see, timings.
- [Snapshots](snapshots.md) — `savevm`/`-loadvm` mechanics and tag discipline.
