# Changelog

All notable changes to Zero Sail are recorded here, in
[Keep a Changelog](https://keepachangelog.com/) style, grouped by
theme under a single Unreleased section. There are no tagged
releases yet, so there are no version sections: this file is a
milestone log derived from the README Status list and the git
history (`git log --oneline`), not a release record. The release
process itself is still TBD — Phase 5 first-run UX (setup wizard,
checkpoint commands) is implemented; release packaging (icon,
installer) is planned but undecided; see
[README Packaging](README.md#packaging).

## [Unreleased]

### Added

- **Supervisor / QEMU boot path**
  - Hardware probe (`src/probe.rs`, Phase 0): OS/arch, virtualization
    detection, memory/disks, recommended QEMU accelerator (`whpx` /
    `kvm` / `hvf` / `tcg`).
  - QEMU supervisor (`src/supervisor.rs`, Phase 1): locate
    `qemu-system-x86_64`, build launch args, dry-run `plan`, and
    `smoke` (QMP check, clean quit).
  - Tiny Linux boot (`boot-linux`; `scripts/prepare-linux-smoke.py`):
    PASS is the sentinel marker in the serial log (Phase 2a).
  - Android boot (`boot-android`; `scripts/prepare-android.py`):
    Android-x86 9.0-r2 reaches `sys.boot_completed=1` over adb —
    Rank S (Phase 2b). Recorded findings kept as design constraints:
    `-cpu` stays `qemu64` (`host`/`max` trip a WHPX XSAVE bug), and
    the serial-console socket + static 10.0.2.15 + adbd-on-TCP-5555
    workaround for the guest NIC/policy routing.

- **Guest profiles**
  - Android-x86 9.0-r2, Bliss 15.9.2 (Android 12, Houdini in-system)
    and Bliss 16.9.7 (Android 13, `ndk_translation`) as built-in
    `--guest` profiles with per-guest kernel/initrd/ISO/data-disk
    paths (see [docs/guests.md](docs/guests.md)).
  - Host-side prep scripts downloading/verifying/extracting each
    guest ISO into `images/` (`prepare-android.py`,
    `prepare-bliss.py`, with `--version 16` for Bliss 16).
  - Houdini 9 sideload for Android-x86 9 (the ISO ships a 0-byte
    `/system/lib/libhoudini.so` placeholder): the harness fetches
    `houdini9_y.sfs` and pushes it into the guest before launching
    ARM apps.

- **Persistent DATA disk**
  - One-shot Alpine formatter guest creates MBR + ext4 on the
    per-guest qcow2 data disk on first use (`DATA=/dev/sda1`); later
    boots reuse the disk untouched, so apps, settings and completed
    downloads persist (Phase 2c). Formatting detection is
    conservative (ext superblock magic; never wipe on a guess).

- **Display**
  - SDL `--window` display plus headless QMP screendumps and adb
    `input` taps (Phase 3). Interactive VNC display is not implemented;
    a loopback VNC/RFB listener supplies screendumps under headless GL
    (disable with `--vnc-port 0`).
  - Headless GL devices (`--vga-device` with a GL device, e.g.
    `virtio-vga-gl`) use `-display egl-headless,gl=on` automatically
    instead of `-display none`, which would fail to realize; windowed
    GL keeps `-display sdl,gl=on`.
  - VNC/RFB screendump fallback when `egl-headless` has no QMP
    surface: `src/vnc_client.rs` is an RFB 3.8 screendump client and
    the supervisor starts a loopback `-vnc 127.0.0.1:<port>` listener
    (default QMP port + 1; `--vnc-port N` forces a port, `0` disables).
  - Window input (2026-12-12): the classic `-display sdl`
    click-to-grab shape with QEMU's default relative PS/2 mouse —
    the first click inside the window grabs the pointer, Ctrl+Alt+G
    releases, and Android classifies the mouse as a mouse, so
    clicks are taps (live-verified on Bliss 15: guest `BTN_MOUSE`
    + UI reaction). `scripts/input-probe.ps1` synthesizes
    clicks/drags/keys at the SDL window with before/after
    pixel-diff verification.
  - Experimental `--usb-tablet` flag (windowed only, default off;
    2026-12-12): attaches `-device qemu-xhci -device usb-tablet` so
    guest clicks arrive as real TouchEvents — Bliss maps the tablet
    to `touch.deviceType = touchScreen` via its shipped `.idc`, and
    FGO's battle UI ignores mouse-source input (live-proven
    2026-12-12: a delivered BTN_MOUSE click on a dialog button did
    nothing while an adb touch tap at the same coordinates worked).
    Exists to test the classic `-display sdl` + tablet combination;
    caveats recorded in README Phase 3 / user-guide (the
    seamless-cursor-era tablet diagnostics dropped button events —
    the upstream `grab-on-tablet` fix is not in QEMU 11.1.0 — and
    live Bliss 15 testing with the tablet shape booted slowly
    (~11 min vs ~5) and crashed in the drive phase). Unit-tested
    (`args_usb_tablet_flag_adds_xhci_and_tablet_windowed_only`).
  - Seamless mouse input — `scripts/mouse-bridge.ps1` (2026-12-12,
    user-verified): the working input path for FGO's touch-only UI
    (Unity reads `Input.touches`, ignores mouse-source `BTN_MOUSE`).
    A `WH_MOUSE_LL` hook swallows in-window button events (QEMU
    never grabs, cursor never warps), passes motion through, maps
    client→guest px via `wm size`, and injects `adb input tap`; a
    synthetic Alt keypress + `SetForegroundWindow` re-creates
    click-to-focus (in-window clicks only, skipped when already
    focused) — no Ctrl+Alt+G, no title-bar clicking. Verdict +
    usage: [user-guide](docs/user-guide.md), troubleshooting.
  - `scripts/parse-anim.py`: SurfaceFlinger `--latency` ring →
    attack-animation frame intervals + FPS; the metric behind the
    combat-animation finding (attack-animation period-avg 8.83 FPS on
    r5 vs 7.34 FPS same-session baseline r6; tail-medians 13.10 /
    11.46).

- **Snapshot flags**
  - `--snapshot-after-boot <tag>` and `--loadvm <tag>`: internal
    qcow2 `savevm` capture after boot, restore instead of
    cold-booting. Measured on Bliss 16/TCG: restore waited 26 s to
    `boot_completed=1` vs ~3 min cold (adbd at 2m10s; VM state
    5.81 GiB on the data qcow2). Restore requires the same
    accel/cpu/smp/memory tuple and reverts the disk to the snapshot
    point.
  - `--snapshot-before-shutdown <tag>`: end-of-run checkpoint hook
    (e.g. post-download state), implemented and unit-tested; first
    full classification-run use completed 2026-12-11 (the `downloaded`
    snapshot, 7.58 GiB on `bliss16-data.qcow2`, host 19:12:58,
    VM_CLOCK 01:23:22, at the end of the Bliss 16/TCG classification
    run). The run's `login` snapshot (tag `bliss16-login`) is
    restore-verified: `--loadvm bliss16-login` waited 27 s and its
    screendump matched the capture-time TIPS LOADING frame.
  - `--skip-install` (`fgo-test` only): resume mode for `--loadvm`,
    first fully exercised 2026-12-11 — restored the 77.4% download
    checkpoint (`bliss16-download-tcg-max-smp4-8192`, saved 18:18:47)
    and the download resumed to completion in the restored session
    (restored connections recovered, per-file retry).
  - Swipe-up lock-screen unlock appended to both unlock sequences
    (snapshot-restored Bliss 16 guests need it; dismiss without the
    swipe did not unlock).
  - Mechanism, tag-tuple discipline and trade-offs:
    [docs/snapshots.md](docs/snapshots.md).

- **FGO investigation (`fgo-test`, Phase 4 — in progress)**
  - Install user-supplied splits, launch, drive the opening screens
    with taps, and classify from screendumps + logcat. No proprietary
    data is bundled or downloaded.
  - Results so far, recorded once in
    [README Phase 4 results](README.md#phase-4-results-so-far):
    Rank A (launch) reached wherever the bundle launches; the
    1.37 GB download completes on Bliss 15 ARM32 (Rank C+; Rank B−
    attempted — title loading reached, title never rendered), followed
    by a deterministic title-load crash attributed to 32-bit
    virtual-address exhaustion; Bliss 16 arm64 under TCG reached
    Rank B (title rendered, touch verified) and Rank D (login reached
    on a fresh install) on 2026-12-11 — see the next entry.
  - **Bliss 16/TCG classification run completed (2026-12-11):**
    restored from the 77.4% download checkpoint via
    `fgo-test --skip-install`; the download resumed to completion,
    the ~15 min title LOADING rendered the title screen (Rank B,
    touch verified), `TopLogin` completed and the tutorial flow
    reached `BattleScene` setup (Rank D), ending on a TIPS LOADING
    frame into battle with no crash/tombstone lines. Rank EX was not
    assessed/claimed (battle's first frame not framed). Caveat: the
    Terminal home UI sat behind identical white transition frames, so
    progression rests on the logcat scene chain + story/TIPS frames.
    A Play Integrity `requestIntegrityToken` ran during the download;
    no rejection dialog was observed and `TopLogin` still completed
    (no token success/failure claim beyond that). Existing-save
    transfer (引継ぎ) was not tested — a fresh install's first login.
  - Blockers fixed or characterised along the way: silent-backend
    `intel-hda` audio device (fixes the CRIWARE null-sample-rate
    crash), immersive-mode confirmation pre-seeding plus a reactive
    GOT IT tap, and the Android-x86 9 post-disclaimer stall
    characterised as a translator (Houdini 9) incompatibility
    rather than a network problem. Bliss 16 under WHPX is blocked
    by the `ndk_translation` F16C check / broken VEX execution; the
    known-working form is TCG with `-cpu max`.
  - In-harness diagnostics: automatic screendumps, full logcat dump
    to file, root `/proc` smaps captures (45 s / drive / late
    labels), and — on Android-x86 only, where the serial shell
    answers — network strace and the `tools/pcdump` SEIZE-based
    PC/stack sampler. An external `scripts/fps-overlay.py` adds a
    live always-on-top sampled frame-change/FPS analytics overlay
    (distinct-hash rate, dump durations, QMP status) for watching a
    running guest, plus a transparent click-through `--integrate`
    mode aligned to the QEMU window (live graph panel, QEMU-title
    FPS~, optional hidden console). See
    [docs/diagnostics.md](docs/diagnostics.md).

- **`fgo-test` driving / launch flags**
  - `--no-drive-taps` (hands-off/user-drive): skip every post-launch
    supervisor tap (toast dismiss, drive taps, late taps) and the
    serial diagnostics; the 45 s capture + final classification still
    run.
  - `--hold-open`: after classification evidence, keep QEMU open
    instead of shutting down; touch `<screendump-dir>/STOP` or type
    `quit` on stdin to stop (then graceful shutdown + verdict).
  - `--setprop KEY=VALUE` (repeatable): apply late-bound Android props
    via `adb shell setprop` after boot/bridge-ready, just before
    launch (supervisor-side, no QEMU arg).
  - `--launch-unity-extra ARGS`: replace the monkey launch with
    `am start ... -e unity "ARGS"` (ignored with `--skip-install`,
    which never relaunches).
  - `--no-reinstall`: skip only `install-multiple` on a cold/restored
    boot whose persistent disk already has the splits (`pm path` +
    package version still verified; Houdini push, bridge wait and
    monkey launch still run; default off).

- **Phase 5 first-run UX (packaging)**
  - `zero-sail setup` (`src/launcher.rs`): console first-run wizard —
    prerequisite checks (QEMU via `locate_qemu`, adb via
    `locate_adb`, and on Windows the `HypervisorPlatform` feature via
    a read-only CPUID hypervisor probe; with no hypervisor running the
    authoritative check needs elevation, so the wizard prints the
    elevated check/enable commands + user-guide pointer), the chosen
    guest profile's kernel/initrd/ISO with the profile-correct
    `prepare-*.py` command and an offer to run it via python
    (streamed), the user-supplied FGO splits dir (base + ABI config
    split; `.xapk` extraction guidance), and the exact `fgo-test`
    command to run next. Non-interactive via `--guest`/`--apk-dir`/
    `--memory`/`--yes` for CI; prompts only on a terminal.
  - `zero-sail checkpoint save|list|restore`: wraps the repo's
    disk-file checkpoint convention (`images/checkpoints/<name>.qcow2`
    + `.sha256` + `.txt` record — the layout the 2026-12-11
    post-download checkpoints established; `savevm` is
    migration-blocked on the WHPX path, so checkpoints are disk
    files, not internal snapshots). `save` copies the profile data
    disk (per-disk in-use probe; source hashed before AND after the
    copy; `qemu-img check`), `list` tabulates with sha256
    re-verification (`--no-verify` skips), `restore` re-verifies
    sha256, keeps a `.bak` of the current disk, copies back, and
    re-checks (interactive confirmation unless `--yes`). Verified
    live 2026-12-12: both existing checkpoints listed with sha256
    ok (~12 GiB re-hashed), and a save/list/restore round-trip on a
    small synthetic qcow2.
  - Unit tests: SHA-256 (standard vectors + streaming equivalence),
    checkpoint name/profile/path validation, record parsing, UTC
    timestamp formatting, flag parsing, and a qemu-img scratch-disk
    round-trip under `target/`. See
    [docs/packaging.md](docs/packaging.md) §3.

### Changed

- **Rank terminology**: the milestone scale is named Rank
  (S / A / C / B / D, plus EX for results past Rank D) with `+`/`−`
  modifiers (milestone fully completed / entered but not achieved);
  the letters and the order the game flow reaches them are retained
  from the earlier scale name noted in the README, and claims were
  only applied where the evidence supports them (e.g. Bliss 15
  download as Rank C+; Bliss 16 download as plain Rank C).
- **Late-phase driving for slow guests**: late observation rounds
  alternate centre taps with the data-update START button position,
  so dialogs appearing well into the late phase on TCG guests still
  get tapped.
- **Boot optimization Phase 1 completed (2026-12-11):** same-session
  cold-boot matrix on Bliss 16/TCG recorded in
  [docs/optimization.md](docs/optimization.md) — no winner. Baseline
  E0 (`tcg, max, smp4, 8192`) remained fastest (watcher
  `boot_completed` 125.6 s, supervisor `waited 121s`); `--smp 8`,
  minimal-CPU ±AVX, `tb-size=2048`, and `--memory 6144` were all
  slower or no better, so the baseline tuple is retained and no
  changed-tuple Phase 2 run/snapshots were triggered.
- **P8 WHPX `ssd=off` test (2026-12-12):** `-accel whpx,ssd=off` on
  the Bliss 15 WHPX route gave battle-dwell parity at 30.57 FPS
  (animation-FPS measurement pending). Disabling WHPX's separate
  security domain is a research-VM-only tradeoff, never a shipped
  default.
- **Helper-script hardening:** `watch-boot.py` now rejects `adb:`-
  prefixed stderr as an adbd answer, validates finite
  `--interval`/`--timeout`, and documents exit codes (130 Ctrl-C,
  argparse 2); `measure-fps.py` marks the
  excluding-screendump-time FPS "not meaningful" when dump time
  collapses its denominator, warns on mixed PNG/PPM bursts, and
  the distinct-frame figure is described as an optimistic
  sampled-frame rate rather than a strict upper bound.
- **Bliss 16/WHPX retest (2026-12-11):** with
  `-cpu qemu64,+ssse3,+sse4.1,+sse4.2,+popcnt,+aes,+pclmulqdq,+f16c,+xsave`
  (XSAVE exposed, no AVX) under WHPX, Bliss 16 still fails:
  `ndk_translation` reports "Cannot process signal 4" (SIGILL) at
  `ConvertF16F32+15`, followed by SIGABRT in the Unity Job.Worker
  thread ~3 s after Unity init (logcat backtrace). Install succeeded;
  FGO was not launched/foregrounded. Legacy-XSAVE-only does not rescue
  VEX F16C under WHPX on this host; Bliss 16 arm64 remains TCG-only
  here.
- **`--no-grab` flag (`boot-android`/`fgo-test`, shared parser) —
  deprecated no-op (2026-12-12):** originally emitted
  `-display sdl,show-cursor=on` plus `-device qemu-xhci` and
  `-device usb-tablet` (absolute pointer; no Ctrl+Alt+G needed).
  Live testing on Bliss 15 (2026-12-12) showed QEMU 11.1/11.2
  Windows SDL builds drop mouse *button* events in both
  seamless-cursor modes: the usb-tablet soft-grab loses buttons
  for absolute devices (motion reached the guest, `EV_KEY` never
  did — the SDL #5301 family plus a static button-state latch in
  `ui/sdl2.c` that swallows later clicks once desynced), and
  `show-cursor=on` + click-to-grab kills button delivery too. The
  classic plain `-display sdl` shape delivers buttons correctly
  (click 1 grabs, click 2+ arrive as taps), so every windowed run
  now uses that shape; `--no-grab` is still accepted but prints a
  deprecation note and changes nothing. Unit-tested
  (`args_respect_sdl_grab_off`,
  `args_vga_gl_windowed_no_grab_is_plain_gl_shape`),
  `plan --window --no-grab` verified.
- **input-probe.ps1 coordinate + window-match fix (2026-12-12):**
  mouse moves now use `SetCursorPos` (raw screen coordinates)
  instead of SendInput ABSOLUTE normalization — on multi-monitor
  hosts the 0-65535 range maps to the primary monitor, not the
  virtual screen, so every click landed at the wrong screen
  position (live-verified: target (896,492) hit (1264,478));
  window matching is now `StartsWith` (title prefix), not
  substring.
- **RAM guardrail commit-aware (Windows, 2026-12-12):** the
  guard's warn/refuse verdict now runs on commit headroom
  (`GlobalMemoryStatusEx` `ullAvailPageFile` via raw FFI, no new
  crate deps) — the ceiling `cannot set up guest memory 'pc.ram'`
  actually hits (reproduced live: 2.6 GiB physical free vs 1.6
  GiB commit free killed a 2048 MiB guest at spawn while the
  physical-only guard merely warned). Physical-RAM pressure alone
  is now a pagefile-backed paging NOTE instead of a warning or
  refusal, so a large pagefile (e.g. 32 GiB on E:) lets guests
  spawn beside RAM-heavy host processes. Off Windows the behavior
  is bit-identical (commit `None` → physical drives the verdict).
  Tests: `ram_guard_commit_bound_reproduces_pc_ram_failure`,
  `ram_guard_physical_tight_commit_ample_is_advisory_not_refusal`.
- Completed Phase 0–3 and 2c entries in the README Status list
  compressed, keeping the load-bearing findings inline.

### Documentation

- **Docs set**: architecture, guests, snapshots, troubleshooting and
  development pages under `docs/`, indexed from the README
  Documentation list, holding the supervisor/QEMU/QMP/serial/adb
  flow, guest profiles and prep scripts, snapshot mechanics and
  measured numbers, recorded failure signatures
  (symptom → cause → fix/diagnostic), and build/test/run commands
  with the `images/` policy.
- **User-facing guides**: user guide (clean-Windows prerequisites,
  first boot, your own splits, screens and measured timings),
  diagnostics runbook (automatic and manual captures, in-guest
  tool builds, frame-file naming, QMP notes), and FAQ with known
  limitations.
- **README readability pass**: TL;DR and quick glossary at the top,
  tightened Phase 4 prose, diagnostics tooling in a collapsible
  section with its heading preserved for anchors; Usage commands
  unchanged.
- This changelog, grouped by theme under Unreleased; release
  process TBD (see the note at the top of this file).
