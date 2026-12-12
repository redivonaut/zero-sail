# Boot-time optimization experiments

Runbook for the Bliss 16 TCG boot-time experiments that follow the
classification baseline recorded in
[README Phase 4 results](../README.md#phase-4-results-so-far). This
page is the experiment plan and results record; measured numbers below
are the 2026-12-11 baseline set (Bliss 16.9.7, QEMU 11.1.0,
Ryzen 7 5700X3D host). Phase 1 results below are the 2026-12-11
same-session matrix; Phase 2 is conditional on a Phase 1 winner.

## Principle: one variable, cold boots first

Snapshot tags encode the **accel/cpu/smp/memory/machine tuple**: a
snapshot restores only under the same tuple it was captured with, and
the harness checks only that the tag exists — matching the tuple is
the operator's responsibility (see
[Tag discipline: encode the tuple](snapshots.md#tag-discipline-encode-the-tuple)).

Changing any tuple element therefore invalidates existing restores, so:

- **Phase 1 — cold-boot-only experiments.** Each candidate changes
  exactly one tuple element versus the baseline, with no `--loadvm`
  and no snapshot flags at all. Evidence is the `boot-android` run
  summary plus the external watcher ([`scripts/watch-boot.py`](../scripts/watch-boot.py)).
- **Phase 2 — exactly one full cold `fgo-test` with the winner.** Only
  the single Phase 1 winner earns a full run, plus fresh snapshots
  captured under the new tuple (below). A boot-time win that does not
  survive a full run is not adopted.

The earlier combined TCG test (`--smp 8` + `tb-size=256` + minimal
CPU, three changes at once) was a **regression** — still adb-offline
at 10m20s. Single-variable only from now on; never rescue a failed
experiment by adding a second change.

## Baseline tuple and measured numbers

Baseline (TCG): `--accel tcg --cpu max --smp 4 --memory 8192`, machine
`q35` (the `boot-android`/`fgo-test` default in `src/main.rs`; the
commands below rely on that default rather than passing `--machine`).

Measured on the reference host (see
[compatibility.md](compatibility.md)):

- **Historical** cold boot: adbd first answers a shell command at
  **2m10s** (130 s); `sys.boot_completed=1` observed by **≤3m14s**
  (≤194 s). Superseded for Phase 1 comparison by the same-session
  re-measure in the [results table](#results-table) (adbd 100.0 s;
  boot_completed 125.6 s). The source measurement polled every 15 s,
  hence the ≤ (see
  [Measured numbers](snapshots.md#measured-numbers-bliss-16-tcg)).
- Snapshot restore to `boot_completed=1`: `waited` **26–29 s**
  (snapshots.md records a 26 s measurement).
- Resumed download segment 77.4% → 100% in ~13 min (**~1.8%/min**,
  measured). The 2–5%/min figure in [faq.md](faq.md#why-is-tcg-so-slow-what-fps-should-i-expect)
  / [user-guide.md](user-guide.md#7-how-long-things-take-measured-not-promised)
  is a circa estimate for the in-game download generally, not this
  resumed segment.
- Title LOADING: **~15 min** from download done (18:35 host time) to
  the title point (18:50 host time).
- Title RSS: **2.65 GiB**.

## Phase 1 — cold-boot experiments

### Procedure

Run one experiment at a time, sequentially, on the same host and the
same persistent data disk (see [Risks](#risks-and-notes) — never two
guests at once). Two terminals:

Terminal A — the watcher, started **just before** launching QEMU,
because its elapsed clock starts at script start
([watch-boot.py](../scripts/watch-boot.py)):

```bash
python scripts/watch-boot.py --addr 127.0.0.1:5555 --interval 5 --timeout 900
```

(Add `--adb <path>` if `adb` is not on `PATH`. The watcher prints the
first-adbd-answer and `boot_completed=1` lines with elapsed seconds,
exits 0 on boot, 2 on its own overall timeout, 1 if adb cannot be
found, and 130 on Ctrl-C; argparse validation errors also exit 2.)

Terminal B — the experiment itself, in the baseline shape with exactly
one element changed (full commands in the matrix below). Baseline
form, for reference:

```bash
cargo run --quiet -- boot-android --guest bliss16 --accel tcg --cpu max --memory 8192 --smp 4 --timeout 600
```

There is deliberately **no** `--loadvm` and no `--snapshot-*` flag in
any Phase 1 command: those would make the run a restore/recapture,
not a cold boot. (There is no `--loadvm-free` flag — cold simply means
omitting `--loadvm` and the snapshot flags.) `--accel` takes a full
string (`tcg,thread=multi,tb-size=2048` is one value, per
`parse_config_args` in `src/main.rs`), as does
`--cpu`; quote either value when it contains commas, as shown below.

### What to record for every run

- Watcher line: first adbd answer, elapsed **s**.
- Watcher line: `boot_completed=1`, elapsed **s** (or "never").
- Supervisor summary line verbatim: `waited Xs; sys.boot_completed='…'`
  and the final `boot-android OK` / `NOT COMPLETE` verdict. The
  supervisor clock starts at QEMU spawn and it polls every 10 s after
  an initial 15 s (Phase 1 measurements, pre-patch; since `f1b8c12`
  the first attempt is at 5 s with 2 s cadence once adbd answers), so `waited` cross-checks the watcher's
  script-start clock rather than replacing it. Note the baseline
  watcher polled at 15 s and Phase 1 uses 5 s: treat differences on
  the order of the poll interval cautiously.
- Screendump path from the summary. `boot-android` defaults to
  `images/android-boot.png` and overwrites it (and the serial log,
  `images/android-boot.log`) every run — copy either aside before the
  next experiment if you want to keep it (see
  [diagnostics.md](diagnostics.md#run-outputs-and-frame-file-naming)).

### Abort criteria

- **No adbd answer by 10m20s after QEMU start** is the regression
  signature of the discarded combined run (still adb-offline then) —
  abort and record the experiment as failed. In practice the Phase 1
  `--timeout 600` ends the supervisor side at 600 s, just short of
  that point: a supervisor timeout with no adbd answer is the same
  abort outcome. Do not raise the timeout or add a second variable to
  chase it; stop the watcher (Ctrl-C) once the supervisor summary
  prints.
- `boot-android NOT COMPLETE` at 600 s with adbd up but
  `boot_completed` never 1: record the adbd time, boot_completed as
  missing, and mark failed — not a winner.
- Watcher exit 2 (its 900 s timeout) before `boot_completed=1`:
  failed, whatever the supervisor side shows.
- A logo/boot animation is **not** success and not a reason to stop
  early: it appears within ~1 min and does not indicate adbd
  reachability (see
  [adb not ready during long TCG boots](troubleshooting.md#adb-not-ready-during-long-tcg-boots-normal)).

### Experiment matrix (one variable each)

**E1 — `--smp 8`** (only change: smp 4 → 8):

```bash
cargo run --quiet -- boot-android --guest bliss16 --accel tcg --cpu max --memory 8192 --smp 8 --timeout 600
```

**E2a — minimal CPU, with AVX** (only change: cpu `max` → minimal set):

```bash
cargo run --quiet -- boot-android --guest bliss16 --accel tcg --cpu "qemu64,+ssse3,+sse4.1,+sse4.2,+popcnt,+f16c,+xsave,+xsaveopt,+avx,+x2apic" --memory 8192 --smp 4 --timeout 600
```

**E2b — minimal CPU, same minus AVX** (only change versus E2a: `,+avx`
dropped; versus baseline: only the cpu string):

```bash
cargo run --quiet -- boot-android --guest bliss16 --accel tcg --cpu "qemu64,+ssse3,+sse4.1,+sse4.2,+popcnt,+f16c,+xsave,+xsaveopt,+x2apic" --memory 8192 --smp 4 --timeout 600
```

**E3 — accel `tcg,thread=multi,tb-size=2048`** (only change: the accel
string). Note `thread=multi` is already the default for x86_64 TCG,
so the effective test is the larger `tb-size` (default ~1 GiB; the
discarded combined run's `tb-size=256` cut went the wrong direction):

```bash
cargo run --quiet -- boot-android --guest bliss16 --accel "tcg,thread=multi,tb-size=2048" --cpu max --memory 8192 --smp 4 --timeout 600
```

**E4 — `--memory 6144`** (only change: memory 8192 → 6144):

```bash
cargo run --quiet -- boot-android --guest bliss16 --accel tcg --cpu max --memory 6144 --smp 4 --timeout 600
```

### Results table

Fill one row per experiment. Record the supervisor `waited Xs`,
verdict, and screendump path in *notes*.

| Config | adbd s | boot_completed s | Notes |
|---|---|---|---|
| Baseline (E0): `tcg, max, smp4, 8192` | 100.0 | 125.6 | Phase 1 same-session re-measure (5 s watcher poll; supervisor `waited 121s`; PASS, Rank S; screendump `images\fgo-test\opt-E0-baseline.png`). Supersedes the historical 15 s-poll source measurement (adbd 130 s, boot_completed ≤194 s) for Phase 1 comparison. Restore `waited` 26–29 s is a separate snapshot measurement, not this row. |
| E1: `--smp 8` | 125.6 | 151.6 | Supervisor `waited 143s`; PASS, Rank S; screendump `images\fgo-test\opt-E1-smp8.png`. |
| E2a: minimal CPU +avx | 135.7 | 146.2 | Supervisor `waited 143s`; PASS, Rank S; screendump `images\fgo-test\opt-E2a-mincpu-avx.png`. |
| E2b: minimal CPU −avx | 110.3 | 131.1 | Supervisor `waited 122s`; PASS, Rank S; screendump `images\fgo-test\opt-E2b-mincpu-noavx.png`. Adbd answered sooner than E0 after the first poll, but `boot_completed` was later — not a win by the rule below. |
| E3: `tcg,thread=multi,tb-size=2048` | 135.7 | 156.7 | Supervisor `waited 154s`; PASS, Rank S; screendump `images\fgo-test\opt-E3-tb2048.png`. |
| E4: `--memory 6144` | 125.5 | 156.7 | Supervisor `waited 153s`; PASS, Rank S; screendump `images\fgo-test\opt-E4-mem6144.png`. |
| Discarded combined (`--smp 8` + `tb-size=256` + minimal CPU) | — (still offline at 620 s) | — | Regression; do not repeat or revive piecemeal beyond the single variables above. |

**Picking the Phase 1 winner:** the lowest `boot_completed s` that
also completed (PASS, Rank S screendump) without hitting an abort
criterion, corroborated by the supervisor `waited` value. Adbd time
alone does not win — an experiment that answers adbd sooner but
completes no sooner (or later) than baseline has not improved the
boot. If nothing beats the baseline row, there is no winner: keep the
baseline tuple and do not combine "best of" changes, which would be
an untested multi-variable config.

**2026-12-11 Phase 1 result: no winner.** E0 baseline has the lowest
watcher `boot_completed` (125.6 s) and the lowest supervisor `waited`
(121 s). E2b's supervisor `waited` was within 1 s of baseline (122 s)
but its watcher boot was 5.5 s later, and adbd answering sooner does
not win on its own; E1, E2a, E3 and E4 were slower on both clocks
(all still PASS, Rank S). Keep the baseline tuple
(`tcg, cpu max, smp 4, memory 8192`, `q35`) and do not combine "best
of" changes. Because there is no changed winner, Phase 2 below is not
triggered by this matrix and no fresh changed-tuple snapshots are
created.

## Phase 2 — one full cold `fgo-test` with the winner

Exactly one full run, cold (no `--loadvm`, no `--skip-install`),
carrying only the winner's single tuple change. Status 2026-12-11:
not triggered — Phase 1 had no winner (see above), so the baseline
tuple remains adopted and no changed-tuple Phase 2 run or snapshots
are planned from this matrix. Template — substitute the winner row's
one changed element and tag, keep everything else at baseline:

```bash
cargo run --quiet -- fgo-test --guest bliss16 --apk-dir images/fgo/arm64_v8a --accel <accel> --cpu <cpu> --memory <MB> --smp <N> --timeout 600 --rounds 30 --snapshot-after-boot <new-tag>
```

Instantiated for an E1 (`--smp 8`) win — the shape every other winner
follows, with its own row substituted:

```bash
cargo run --quiet -- fgo-test --guest bliss16 --apk-dir images/fgo/arm64_v8a --accel tcg --cpu max --memory 8192 --smp 8 --timeout 600 --rounds 30 --snapshot-after-boot bliss16-tcg-max-smp8-8192-q35
```

`--snapshot-after-boot` captures the fresh boot snapshot under the new
tuple during this same run (after boot/keyguard, before install —
see [snapshots.md](snapshots.md)); restoring it later reverts the disk
to that point, so installs/downloads are redone. To also checkpoint
the end-of-run state, add `--snapshot-before-shutdown <new-tag>-end`
to the same command; that hook's first full classification-run
use completed on 2026-12-11 (see [snapshots.md](snapshots.md)).

### Winner tags for the new tuple

Tags encode accel/cpu/smp/memory/**machine** (`q35`, the subcommand
default). The pre-existing baseline tag `bliss16-tcg-max-smp4-8192`
predates putting the machine in the name — do not reuse it for any
changed tuple:

| Winner | Suggested new tag |
|---|---|
| E1 `--smp 8` | `bliss16-tcg-max-smp8-8192-q35` |
| E2a minimal CPU +avx | `bliss16-tcg-mincpu-avx-smp4-8192-q35` |
| E2b minimal CPU −avx | `bliss16-tcg-mincpu-noavx-smp4-8192-q35` |
| E3 `tcg,thread=multi,tb-size=2048` | `bliss16-tcg-tb2048-max-smp4-8192-q35` |
| E4 `--memory 6144` | `bliss16-tcg-max-smp4-6144-q35` |

For E2 the tag is shorthand (`mincpu` = the exact cpu string in the
matrix above; the `avx`/`noavx` marker keeps the two variants apart).
The tag is a label the harness only checks for existence — the
command-line tuple is authoritative, so keep this mapping with the
run record.

### Metrics to compare against the baseline set

Record host-clock times as the phases scroll by; the harness does not
print all of these intervals itself.

| Metric | How to record it | Baseline |
|---|---|---|
| Install → launch | Host time when the install step completes → host time at launch (the `fgo-launch-6s.png` screendump lands 6 s after launch). | No baseline value in the measured set — the Phase 2 run is the first measurement. |
| Download rate | Two timestamped observations of the data-update % (screendumps): `(end% − start%) / minutes between them`. | Resumed segment 77.4% → 100% in ~13 min (~1.8%/min). Note this is a resumed segment, not a cold 0–100% run — compare like with like where possible. |
| LOADING minutes | Host time at download-done → host time at the title point. | ~15 min (18:35 → 18:50). |
| Title RSS | VmRSS line in the `fgo-smaps-late*` capture taken at the title point (or the matching `fgo-smaps-drive*` if the title arrives during the drive phase); name the file used. See [diagnostics.md](diagnostics.md#automatic-captures-in-fgo-test). | 2.65 GiB |
| Furthest point | Rank reached per the [README rank scale](../README.md#rank-scale-what-done-means-for-research), from the `fgo-test` summary, screendumps and logcat. | Rank D achieved (login through BattleScene setup, 2026-12-11). |
| Boot cross-check | Watcher/supervisor boot times from Phase 1. | Phase 1 E0: adbd 100.0 s; boot_completed 125.6 s (watcher), supervisor `waited 121s`. Historical source measurement: adbd 130 s; boot_completed ≤194 s. |

**Adoption rule:** adopt the winner's tuple only if the full run
reaches at least the baseline furthest point and the Phase 2 metrics
show no regression worth trading away — a boot-only win that slows
the download or the title LOADING, inflates title RSS, or drops the
Rank reached is not adopted. No percentage thresholds are pre-set;
judge from the recorded numbers.

### Fresh snapshot recapture commands

The Phase 2 command above already captures `--snapshot-after-boot`
under the new tag. If a standalone boot snapshot is needed under the
new tuple (or that capture was missed), recapture cold — shown for
the E1 winner; substitute the winner row's tuple and tag otherwise
(timeouts follow the capture/restore example in
[snapshots.md](snapshots.md)):

```bash
cargo run --quiet -- boot-android --guest bliss16 --accel tcg --cpu max --memory 8192 --smp 8 --timeout 900 --snapshot-after-boot bliss16-tcg-max-smp8-8192-q35
# Verify the restore under the identical tuple, and record its `waited`:
cargo run --quiet -- boot-android --guest bliss16 --accel tcg --cpu max --memory 8192 --smp 8 --timeout 300 --loadvm bliss16-tcg-max-smp8-8192-q35
```

## Post-matrix candidates: path to playable (2026-12-11 research)

This section is the FPS/playability candidate table (P1–P9), not
boot-time experiments.

The Phase 1/2 record above describes QEMU 11.1.0. A 2026-12-11
research report ranked the next candidates for getting from the
~0.7 sampled FPS TCG baseline toward playable. None of the guest-tuple
entries below (P1–P9) is adopted yet (P1 tested 2026-12-11, negative;
P8 tested 2026-12-12 — battle-dwell parity at 30.57 FPS,
attack-animation measurement pending; the harness boot-speedup patch
noted next is in tree, commit `f1b8c12`) — they are proposals to
test one variable at a time, in rank order, with the same
single-variable discipline as Phase 1. Gain figures in the report
are estimates unless a measurement is cited.

**Harness boot-speedup patch — in tree (`f1b8c12`).** Not a guest-tuple
candidate (P1–P9 below unchanged): `--no-reinstall` install-skip on an
operator-asserted persistent disk (`pm path`/package verify still
runs; `--skip-install` dominates — see
[snapshots.md](snapshots.md)); boot-poll tightening (first attempt
15 s → 5 s, 2 s cadence once adbd answers, batched release/model);
keyguard-dismiss poll replacing the fixed 3 s/2 s sleeps; adb-root
answer poll; batched `pm path`+`dumpsys` and immersive-seed shells;
foreground poll inside the first 6 s launch window. Estimated savings
(estimates, not yet measurements): WHPX spawn→monkey 59 s → ~47–53 s;
TCG cold −12–25 s; plus install actuals when `--no-reinstall` is used.

The headline item is an upstream QEMU fix merged after 11.1.0:
commit [`3e985595ce`](https://gitlab.com/qemu-project/qemu/-/commit/3e985595ce6fb3b87021137aa49ea661f0c71eb8)
(WHPX XSAVE-state error handling) and commit
[`b63d6420ad`](https://gitlab.com/qemu-project/qemu/-/commit/b63d6420ad98510ff5bdb34ca0e83d7a29bb6719)
(dynamic CPUID[0xD] EBX forwarding). Issue
[#5031](https://gitlab.com/qemu-project/qemu/-/work_items/5031)
reports that backporting both made `failed to get xsave state`
disappear on an Intel host running 11.1.3; issue
[#4196](https://gitlab.com/qemu-project/qemu/-/work_items/4196),
filed against 11.1.0, is the XSAVE buffer-length mismatch. Issue
[#4385](https://gitlab.com/qemu-project/qemu/-/work_items/4385)
(AMD VP-exit-4) reportedly persisted on `q35` machine type across
upstream WHPX patches. These are upstream reports; P1 was tested
locally 2026-12-11 and failed — not an
established or locally verified fix.

| # | Candidate | Mechanism (one line) | Status |
|---|---|---|---|
| P1 | Post-fix QEMU binary via `ZERO_SAIL_QEMU` for Bliss16 WHPX + F16C | The two commits above fix WHPX XSAVE get/set and CPUID[0xD] size reporting that make XSAVE/VEX models fail on 11.1.0–11.1.3; if Hyper-V then delivers the VEX F16C convert, `libndk_translation`'s hard `kHasF16C` check passes *and executes*. | **Tested 2026-12-11 — negative** (main-session live run; evidence `images/fgo-test-p1-weil/fgo-logcat-live.txt`): Weil `qemu-w64-setup-20261211` (self-reports QEMU 11.1.93 / v11.2.0-rc3-12140-g4b87b3e9ee; SHA-512 verified against publisher, installed side-by-side at `C:\qemu-weil12`, selected via `ZERO_SAIL_QEMU`) boots Bliss 16 WHPX (cpu `qemu64,+ssse3,+sse4.1,+sse4.2,+popcnt,+aes,+pclmulqdq,+x2apic,+f16c,+xsave`, smp4/8192/q35) with no XSAVE VP-exit — only repeated `WHPX: Failed to set register 00002095, hr=c0350005` warnings — so the upstream XSAVE-state fix works for boot. But FGO still SIGILLs identically (`ndk_translation` init 20:20:05; `Cannot process signal 4` at `ConvertF16F32+15` 20:20:09; SIGABRT `UnityGfxDeviceW` ~5 s after Unity init): VEX F16C execution remains broken under WHPX on this Ryzen 5700X3D host, Bliss 16 arm64 stays TCG-only here, matching the #5031 pattern (messages vanish, crash persists). No code change — `locate_qemu()` already honors `ZERO_SAIL_QEMU`; do not `--loadvm` old snapshots under the new binary. |
| P2 | Runtime `wm size`/`wm density` downscale (TCG snapshots; the override is accelerator-independent) | SwiftShader rasterization, SurfaceFlinger composition, and screendump cost scale with framebuffer pixels; supervisor taps are fractions of the runtime size, so the harness keeps driving correctly, and the tuple is unchanged so snapshots stay valid. | Untried on a restored session; a mid-battle `wm size 640x480` attempt on the Bliss 15 WHPX route only letterboxed because Unity's surface does not resize live ([diagnostics.md](diagnostics.md#title-screen-fps-method-sf---latency--thread-census-2026-12-11)) — invalid as a raster test. Correct method: set size/density **before** app launch. Plausibly 1.5–2.5× render-bound gain *(est., unmeasured)* at 640×480 vs 1024×768 — iteration speed on TCG, not playability alone. Treat as a per-boot runtime setting (override persistence across reboot unverified) and reapply after restore. |
| P3 | Bliss `ANGLE=1` append | Bliss cmdline docs: `nomodeset ANGLE=1` or `HWACCEL=0 ANGLE=1` in a VM selects SwiftShader-Vulkan via ANGLE (SwANGLE) instead of the legacy SwiftShader EGL fork. | Untried; append-only (no code change) but needs a cold boot, so the login snapshot cannot be reused. Unknown sign/magnitude *(no perf data found)* — falsify cheaply and verify the renderer actually changed (`dumpsys SurfaceFlinger` / `ro.hardware.egl`). |
| P4 | VirGL `virtio-vga-gl` + `HWC=drm_minigbm`/`GRALLOC=minigbm_arcvm` | Guest Mesa virgl forwards GLES to the host `libvirglrenderer`/ANGLE GPU (the research report notes the host DLLs are present in the installed QEMU), removing SwiftShader from the guest CPU path; needs modeset, so drop `nomodeset HWACCEL=0`, plus `video=<res>` in the append. | **Research update 2026-12-11; headless smoke PASSed, FGO-under-VirGL pending, arm64 r1 NEVER-LAUNCHED** — status, evidence and TODOs in [P4 - VirGL deep-dive](#p4---virgl-deep-dive). |
| P5 | TCG `tb-size=2048`, separately `--smp 8`, as sustained-FPS single variables | `tb-size=2048` delays full TB-cache flush/retranslation of hot Unity+`ndk_translation` code; `--smp 8` gives job/render workers more vCPUs. Boot time is not the metric (Phase 1 E3/E1 already boot slower — see the results table above). | Untried for *sustained* FPS; modest at best *(est. 0–50%)* and each is a tuple change that invalidates snapshots, so only after P2/P3. Never combine the two. |
| P6 | Bridge-version identification props | Query Bliss15's in-system Houdini version (`ro.dalvik.vm.native.bridge` / logcat `Found … libhoudini.so`) and Bliss16's `ro.ndk_translation.version` to select the correct transplant candidate. | Diagnostic only, trivial cost — grab during any scheduled run; Bliss15's Houdini version is currently unrecorded locally. De-risks P7. |
| P7 | Houdini 13 transplant into Bliss16 | Intel Houdini 13.0.0a (WSA13, `wsa-13` branch) replaces `libndk_translation` and has no documented F16C requirement, avoiding the F16C gate entirely; needs props + binfmt_misc registration and a repacked/overlay system image (Bliss `system.sfs` is read-only). | Licensing-gated — do not bundle or commit the blobs; treated like the user-local `houdini9_y.sfs` precedent at most, and there is no official endpoint for Houdini 13. Maintainer decision required before this leaves the documented-option state; staged smoke test (Houdini loads, test binary runs) before any FGO attempt. |
| P8 | `-accel whpx,ssd=off` on any working WHPX route | Disabling WHPX's separate security domain gives a significant MMIO performance increase (QEMU WHPX doc); software-rendered framebuffers are MMIO-heavy. | **Tested 2026-12-12 — dwell parity; animation pending** (Bliss 15 WHPX route, single variable vs the r5/r6 baselines): battle dwell median 32.711 ms = 30.57 FPS — identical to baseline (Unity 30-cap, no dwell headroom, as expected). The discriminating metric — attack-animation FPS (r6 same-session baseline: period-avg 7.34 FPS / median 11.46; r5: period-avg 8.83 FPS / tail-median 13.10) — is mid-measurement (SF `--latency` capture window armed; in-combat input verified: host taps → guest `BTN_MOUSE`). Methodology note: continuous 2.5 s adb polling degraded guest frame pacing to ~18 FPS (measurement artifact); 8 s polling verified cadence-clean (30.6 FPS); baselines used one-shot samples. Security tradeoff (a Hyper-V mitigation switched off) — documented local research-VM setting only; never a shipped default. |
| P9 | `--machine pc` probe for WHPX F16C on the old binary | QEMU's WHPX quick-start uses `-M pc` while the local default is `q35`; XSAVE handling is accel-level, not chipset-level, so the prior is low. | Low prior *(est. <10%)*; a one-flag cold test worth running only if P1 is unavailable. Issue #4385 persisting on `q35` argues machine type is not the lever. |

### P4 - VirGL deep-dive

**Research update 2026-12-11 — was blocked/unverified (headless smoke since PASSed, below):** `-display none` + a GL device realize-fails; `--window` was required until egl-headless plumbing landed. Shipped ISOs contain a Virgl boot entry (`HWC=drm_minigbm GRALLOC=minigbm_arcvm`). Kernels are 6.1.112 with `CONFIG_DRM_VIRTIO_GPU=m` (module load by Bliss init **UNKNOWN** — TODO: verify). Guest Mesa 24.0.8 is GL-only: no Venus/Vulkan (Venus needs ≥24.2), and no venus/blob/hostmem on WIN32. QMP screendump is likely black under `sdl,gl=on` — judge by the `--window` framebuffer + `adb screencap`, not QMP frames.

The supervisor's `--vga-device` plumbing (`-vga none` + `-device D`, `sdl,gl=on` when windowed) exists; since `97cc990` headless GL devices also get `-display egl-headless,gl=on` automatically, so VirGL runs no longer require `--window`. Distinct from the wedged `drmfb`+`gbm` on std VGA — here a real DRM device is intended.

**Host GPU update 2026-12-11:** an RTX 5070 is present (`Win32_VideoController`), so the VirGL→ANGLE→D3D11 hardware path is viable on this host (not WARP-only).

Headless VirGL plumbing is live (`97cc990`: headless GL devices auto-use `-display egl-headless,gl=on`); the Bliss 15 WHPX headless VirGL boot-smoke **PASSed 2026-12-11 21:27** (boot 32 s to `sys.boot_completed=1`; GLES `Mesa, virgl (ANGLE (NVIDIA GeForce RTX 5070…), OpenGL ES 2.0 Mesa 24.0.8`) — **pending** honesty retained for FGO-under-VirGL: `fgo-test` virgl-r1 **HUNG at Unity gfx init** (last Unity log `Product Name: Fate/GO` 21:29:47, no disclaimer and no Fatal signal through log end 21:33:10, on the smoke's `GRALLOC=minigbm_arcvm` pairing; host `SET_SCANOUT` spam decoded — ctrl `0x103` = `VIRTIO_GPU_CMD_SET_SCANOUT`, error `0x1203` = `VIRTIO_GPU_RESP_ERR_INVALID_RESOURCE_ID`, i.e. invalid-resource, narrowed to unknown resource or no D3D11 shared texture). Fix candidate `GRALLOC=minigbm` — **TODO live**. An arm64 VirGL driver is prepped temp-only (enriched CPU string, `GRALLOC=minigbm` default; **not executed**).

QMP screendump under `egl-headless` + `virtio-vga-gl` fails `no surface` deterministically: after guest `SET_SCANOUT` the console kind is `SCANOUT_TEXTURE` and `qemu_console_surface()` returns NULL for non-SURFACE kinds, despite egl-headless's pixman shadow surface; since `5269df8` the supervisor automatically falls back to a loopback VNC/RFB screendump for headless GL (QMP attempted first), with adb `screencap` remaining the independent cross-check (346,098 B screencap captured in the smoke).

QEMU exited `0xc0000005` after the smoke (supervisor had already recorded boot-android OK, **Rank S**) — watch item.

FGO-under-VirGL remains **pending/TODO** on both bundles.

The arm64 r1 run (2026-12-11 evening; `GRALLOC=minigbm`, `HWC=drm_minigbm`, `video=1280x720`) was **NEVER-LAUNCHED**: Unity hardware-warning → "Unable to initialize the Unity Engine Graphics API"; 52× `SET_SCANOUT` (ctrl `0x103` / error `0x1203`; same root-cause family as the ARM32 hang, error-exit manifestation); supervisor VNC+QMP screendumps all failed (0 frames; driver adb screencaps worked); QEMU exited `0xc0000005` (access violation) at the end of r1. That falsifies the simple "drop `_arcvm`" fix for arm64.

Next candidate V2 `HWC=drmfb` is prepped temp-only (**TODO** live; not run).

### Confirmed dead ends (do not retry)

- **`icount` for FPS** — system emulation falls back to
  single-threaded round-robin under `-icount` per QEMU's MTTCG
  design doc; it is a determinism tool that costs wall-clock speed.
  Source: https://www.qemu.org/docs/master/devel/multi-thread-tcg.html
- **Explicit `thread=multi`** — already the default for x86_64
  TCG (same doc; also Phase 1 E3 above). No-op.
- **qemu-3dfx** — Glide/Mesa passthrough patching QEMU ≤9.2 for
  *Windows* guests with guest-side DLL wrappers; the Android
  mechanism is upstream `virtio-vga-gl` + guest Mesa virgl (P4).
- **BlissOS 14 on Windows QEMU** — Bliss's own QEMU guide says it
  will not work due to the lack of software rendering on Bliss 14;
  no newer sourced contradicting evidence was found.
  Source: https://docs.blissos.org/installation/install-in-a-virtual-machine/install-in-qemu/
- **BlissOS 17 as an alternative guest** — the SourceForge
  `BlissOS17/` folders are empty placeholders (0 downloads), so
  there is no image to boot. (BlissOS 20 exists only as a tablet
  OTA zip, not this harness's ISO/direct-kernel layout — watch
  item only.)
- **More F16C feature-subset permutations on QEMU 11.1.0** —
  locally proven SIGILL with `+f16c,+xsave` (no AVX) and with AVX;
  retesting subsets on the old binary is confounded. Change the
  binary (P1) or avoid the path (P7) instead of reshuffling flags.
- **`HWC=drmfb GRALLOC=gbm` on std VGA** — local boot wedge with
  no DRM device present; the documented DRM pairings need an
  actual DRM device (P4).
- **`dumpsys gfxinfo` as FPS evidence** — locally established
  undercount of Unity's surface (see
  [diagnostics.md](diagnostics.md)); use `scripts/measure-fps.py`
  bursts on animated screens only.

## Risks and notes

- **Never run two guests concurrently.** Every run binds QMP
  `127.0.0.1:4444`, the adb hostfwd `127.0.0.1:5555`, and the serial
  socket `127.0.0.1:7777`, and opens the same per-guest data disk
  (`images/bliss16-data.qcow2` for this guest — see the profile table
  in [guests.md](guests.md#profile-table)). A second guest collides
  on all four.
- **No WHPX variants in this matrix.** The Phase 1 matrix is TCG-only
  (Bliss 16 arm64 needs it on this host). On the reference host WHPX
  is only viable with `-cpu qemu64`: `host`/`max` trip the XSAVE
  signatures, and the minimal-CPU strings above are TCG experiments,
  not WHPX fixes — see the
  [XSAVE signature](troubleshooting.md#whpx-crashes-with--cpu-host-or-max-xsave--vp-exit),
  the [F16C/VEX signature](troubleshooting.md#ndk_translation-khasf16c-abort-and-sigill-with-vex-bliss-16),
  and the [host caveat](compatibility.md#host-cpu-caveat-whpx--xsave-ryzen-7-5700x3d-reference-host).
  Even a `qemu64` WHPX boot does not make WHPX viable for the Bliss 16
  game bundle (the `ndk_translation` F16C path — same link).
- **Cold Bliss 16 boots land on the lock screen** (swipe-up unlock;
  see [Keyguard lock after snapshot restore](troubleshooting.md#keyguard-lock-after-snapshot-restore)).
  This is irrelevant to Phase 1: `boot-android` polls
  `sys.boot_completed` over adb and never needs the unlock. It only
  matters inside `fgo-test`, which already sends the swipe.
- **"Cold" means no snapshot restore, not a fresh disk.** Phase 1
  boots reuse the persistent `DATA=` disk untouched, exactly like the
  baseline measurement; do not wipe or recreate it between
  experiments.
- **Quote the comma strings** (`--accel`, minimal `--cpu`) exactly as
  in the matrix — unquoted, a shell may split them into separate
  arguments and the harness would receive a truncated value.
- E2 note: Phase 1 only proves the guest *boots* (Rank S) under the
  minimal CPU. A feature the boot reaches but the game later needs
  would only show up in Phase 2 — which is why Phase 1 winners are
  not adopted on boot time alone.

## See also

- [Snapshots](snapshots.md) — tag discipline, capture/restore mechanics, measured numbers.
- [Troubleshooting](troubleshooting.md) — TCG/WHPX failure signatures.
- [Compatibility](compatibility.md) — tested versions and the WHPX/XSAVE host caveat.
- [Guests](guests.md) — profiles, disks, accel/CPU constraints.
- [Diagnostics](diagnostics.md) — automatic captures and frame-file naming.
- [README Usage](../README.md#usage) — the known-working Bliss 16 TCG forms these experiments vary.
