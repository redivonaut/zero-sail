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

- Cold boot: adbd first answers a shell command at **2m10s** (130 s);
  `sys.boot_completed=1` observed by **≤3m14s** (≤194 s). The source
  measurement polled every 15 s, hence the ≤ (see
  [Measured numbers](snapshots.md#measured-numbers-bliss-16-tcg)).
- Snapshot restore to `boot_completed=1`: `waited` **26–29 s**
  (snapshots.md records a 26 s measurement).
- Resumed download segment 77.4% → 100% in ~13 min (**~1.8%/min**).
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
  an initial 15 s, so `waited` cross-checks the watcher's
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

## Risks and notes

- **Never run two guests concurrently.** Every run binds QMP
  `127.0.0.1:4444`, the adb hostfwd `127.0.0.1:5555`, and the serial
  socket `127.0.0.1:7777`, and opens the same per-guest data disk
  (`images/bliss16-data.qcow2` for this guest — see the profile table
  in [guests.md](guests.md#profile-table)). A second guest collides
  on all four.
- **No WHPX variants in this matrix.** The experiments are TCG-only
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
