# Zero Sail (zero-sail) — research prototype

A Rust supervisor/launcher exploring how far the Fate/Grand Order (FGO)
Android APK gets under a general-purpose emulator on PC — and exactly
where/why it blocks. Windows-first (QEMU `whpx` accelerator — Windows
Hypervisor Platform), portable to Linux (`kvm`) and macOS (`hvf`) later.
Not a finished product; see the rank scale below.

## TL;DR

- **What it is:** a Rust launcher/supervisor that runs Android guests in QEMU
  and records how far the FGO APK gets, and where/why it stops. A research
  prototype, not a product.
- **Headline:** Android boots (**Rank S**) on every guest tried and FGO
  launches (**Rank A**). Best result per guest:
  - **Bliss 15 arm64, WHPX:** **Rank EX** (2026-12-11 r4) — title rendered,
    login completed, tutorial battle entered and combat resolved. Dwell
    30.57 FPS; attack animation 7.3–13.1 FPS.
  - **Bliss 16, TCG:** **Rank B + Rank D** (title rendered + touch verified;
    login reached and tutorial flow entered through `BattleScene` setup).
    Rank EX not claimed.
  - **Bliss 15 ARM32, WHPX:** **Rank C+** (1.37 GB download completes);
    Rank B− attempted (title loading reached, title never rendered; 32-bit
    VA exhaustion).
  - **Android-x86 9, WHPX:** **Rank A** (disclaimer), then a post-disclaimer
    stall.
- **How to try it:** see [Usage](#usage). You supply your own FGO splits and
  Android images — nothing proprietary is bundled or downloaded.

## Rank scale (what "done" means for research)

Formerly called tiers; the letters are retained.

Listed in the order the game flow reaches them (download before title,
despite the B/C lettering). Modifiers: + = milestone fully completed
(exceeds the minimum definition); − = milestone entered but not achieved
(e.g. its loading screen/dialog reached, the milestone itself not rendered).

- **S** — Android boots under this launcher
- **A** — FGO installs/launches (splash screen)
- **C** — Asset download progresses
- **B** — Title screen renders, touch input works
- **D** — Login reached (integrity/emulator checks may block here; a clean,
      documented rejection is a valid result)
- **EX** — beyond the standard scale: reserved for results past Rank D
      (e.g. sustained tutorial/gameplay). Unquantifiable/outside this
      ladder; reached on Bliss 15 arm64 WHPX (2026-12-11 r4).

### Quick glossary

- **WHPX** — Windows Hypervisor Platform, QEMU's hardware accelerator on
  Windows (fast; uses real CPU virtualization).
- **TCG** — QEMU's software CPU emulation (Tiny Code Generator): works
  without hardware virtualization, but much slower.
- **VA** — virtual address space, the memory a process can address;
  32-bit processes cap at 4 GiB (central to the Bliss 15 crash below).
- **Houdini / `ndk_translation`** — ARM-to-x86 translation layers inside
  some Android guests that let ARM apps run (Houdini on Android-x86 and
  Bliss 15; `ndk_translation` on Bliss 16).
- **smaps / RSS** — `/proc/<pid>/smaps` reports a process's memory
  mappings; RSS (resident set size) is the RAM actually held for it.
- **Rank modifiers** — `+` = milestone completed beyond the minimum;
  `−` = milestone entered but not achieved.
- **Run IDs** — `rN` = an FPS measurement round; `RN` = a bring-up
  experiment run (e.g. R4c). Results carry their date.

## Status

- [x] **Phase 0/1** — hardware probe (`src/probe.rs`); QEMU supervisor
  (`plan`, `smoke`).
- [x] **Phase 2** — tiny Linux boot; Android boot (**Rank S**); persistent
  `/data` disk (`DATA=/dev/sda1`, one-shot Alpine formatter).
- [x] **Phase 3** — display + input: SDL window (click-to-grab; Ctrl+Alt+G
  releases) or headless QMP screendumps/adb `input`; headless GL devices get
  `-display egl-headless,gl=on` automatically with a loopback VNC/RFB
  screendump fallback. An experimental windowed `--usb-tablet` touch path
  exists; see [troubleshooting](docs/troubleshooting.md).
- [ ] **Phase 4** — FGO investigation (`fgo-test`); results below.
  Bliss 16 WHPX is blocked upstream (F16C/VEX); Bliss 15 ARM32 is blocked
  by 32-bit VA exhaustion at title load.
- [ ] **Phase 5** — packaging / first-run UX: `setup` and `checkpoint` are
  implemented (`src/launcher.rs`); release packaging is planned
  ([docs/packaging.md](docs/packaging.md)).

Hardware constraints: WHPX requires the `qemu64` CPU family (no XSAVE
exposure); the Bliss 15 enriched default and the Bliss 16 TCG-only form are
in [Guests](docs/guests.md). Supervisor hardening adds phase-aware early
exit and a host RAM guardrail (`--ram-guard-gb`, commit-aware on Windows).

## Documentation

- [Architecture](docs/architecture.md) — CLI, supervisor, QEMU/QMP/serial/adb driving, the `DATA=` disk/formatter, and run outputs.
- [Guests](docs/guests.md) — built-in guest profiles, kernel append lines, ARM bridges, accel/CPU constraints, and prep scripts.
- [Snapshots](docs/snapshots.md) — `--snapshot-after-boot` / `--loadvm` / `--snapshot-before-shutdown` / `--skip-install`: mechanics, tag rules, and restore trade-offs.
- [Troubleshooting](docs/troubleshooting.md) — recorded failure signatures as symptom → cause → fix/diagnostic.
- [Development](docs/development.md) — build/test/run commands, repo layout, environment variables, `images/` policy, and code-style notes.
- [User guide](docs/user-guide.md) — clean-Windows first run: prerequisites, guest prep, first boot, your own splits, screens and timings you will see.
- [Packaging](docs/packaging.md) — Phase 5: first-run wizard + checkpoint commands (implemented) and the release-packaging analysis.
- [Optimization](docs/optimization.md) — single-variable boot/load experiment runbook, measured baselines, and the lever table.
- [Diagnostics](docs/diagnostics.md) — automatic `fgo-test` captures, manual adb captures, in-guest tool builds, frame-file naming, and QMP notes.
- [FAQ](docs/faq.md) — honest answers and known limitations (login/save status, TCG speed, downloads, audio, missing hardware).
- [Changelog](CHANGELOG.md) — milestone log grouped by theme under Unreleased; no tagged releases yet.
- [Compatibility](docs/compatibility.md) — tested QEMU/adb/guest versions, WHPX accelerator and XSAVE-caveat host context, per-guest Rank results, and explicitly untested combinations.
- [Contributing](CONTRIBUTING.md) — build/test/run commands, repo layout, `images/` policy, Rank terminology, and PR expectations.
- [Security](SECURITY.md) — local research-tool threat model and private vulnerability reporting.

## Prerequisites (Phase 1+)

- QEMU (`qemu-system-x86_64` on PATH, or set `ZERO_SAIL_QEMU` to its path)
- Android platform-tools (`adb`)
- On Windows: the `HypervisorPlatform` optional feature, checked elevated:

```powershell
Get-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform
```

## Usage

```bash
cargo run -- probe            # human-readable report
cargo run -- probe --json     # machine-readable report
cargo run -- check-qemu       # find QEMU + version
cargo run -- plan             # dry-run: print the QEMU command line
cargo run -- smoke            # spawn QEMU (no guest), QMP check, clean quit
cargo run -- smoke --window   # same, with an SDL window (Phase 3)
python scripts/prepare-linux-smoke.py   # fetch tiny Linux guest into images/
cargo run -- boot-linux       # boot it headless; PASS = serial-log marker seen
python scripts/prepare-android.py       # fetch Android-x86 9.0-r2 ISO + kernel/initrd
cargo run -- boot-android     # boot Android headless; PASS = adb sys.boot_completed=1 ([--window] [--no-grab])
cargo run -- fgo-test         # Phase 4: install splits from images/fgo/armeabi_v7a,
                              # launch FGO, screendumps + logcat to images/fgo-test/
                              # (--rounds N shortens late observation; default 8)
python scripts/prepare-strace-guest.py  # fetch in-guest strace tools (+ build
                              # tools/pcdump per that script's docstring)
# Bliss guests (profiles built in; prep downloads+verifies+extracts):
python scripts/prepare-bliss.py            # Bliss 15.9.2 (Houdini bridge)
python scripts/prepare-bliss.py --version 16  # Bliss 16.9.7 (ndk_translation)
cargo run -- boot-android --guest bliss
cargo run -- fgo-test --guest bliss --rounds 6 --window  # --window: interactive SDL window — first click in it grabs the pointer, Ctrl+Alt+G releases
# Experimental touch path (windowed only): --usb-tablet attaches qemu-xhci +
# usb-tablet so guest clicks arrive as TouchEvents (FGO's battle UI ignores
# mouse-source input); default off — caveats in Status/Phase 3 above.
# Bliss 16 under the default WHPX aborts (ndk_translation F16C check, see
# Phase 4 results); the known-working form is TCG, which is slow, so allow
# many rounds:
cargo run -- fgo-test --guest bliss16 --apk-dir images/fgo/arm64_v8a --accel tcg --cpu max --rounds 30
# Snapshot a booted guest, then restore it instead of cold-booting
# (measured on Bliss 16/TCG: restore waited 26s vs ~3 min cold boot;
# snapshot VM state 5.81 GiB on the data qcow2. Same accel/cpu/smp/memory
# required; restore reverts the disk, so installs/downloads are redone):
cargo run -- boot-android --guest bliss16 --accel tcg --cpu max --memory 8192 --smp 4 --timeout 900 --snapshot-after-boot bliss16-tcg-max-smp4-8192
cargo run -- boot-android --guest bliss16 --accel tcg --cpu max --memory 8192 --smp 4 --timeout 300 --loadvm bliss16-tcg-max-smp4-8192
# First-run wizard (prereqs + guest-prep offer + splits check, then the
# exact fgo-test command; --guest/--apk-dir/--yes for CI):
cargo run -- setup --guest bliss --yes
# Disk-file checkpoints under images/checkpoints/ (savevm is
# WHPX-blocked, so checkpoints are disk files, not internal snapshots):
cargo run -- checkpoint save --profile bliss --name post-download
cargo run -- checkpoint list
cargo run -- checkpoint restore --profile bliss --name post-download
cargo test                    # unit tests (accel selection, QEMU args)
```

## Phase 4 results so far

FGO v2.141.1, from user-supplied splits in `images/fgo/` (never committed).
Normal flow: Type-Moon logo → fiction disclaimer → CONNECTING → data-update
dialog (1.37 GB) → title → login/tutorial.

| Guest | Bundle | Accelerator | Furthest reached | First blocker |
|---|---|---|---|---|
| Android-x86 9.0-r2 | armeabi-v7a | WHPX | Disclaimer (Rank A) | Post-disclaimer stall, see below |
| Bliss 15.9.2 (Android 12) | armeabi-v7a | WHPX | Download complete (Rank C+) | Title-load crash: 32-bit VA exhaustion |
| Bliss 15.9.2 | arm64-v8a | WHPX, enriched default `-cpu` | Battle entered + combat resolved (Rank EX, 2026-12-11 r4) | Bare `qemu64` dies instantly (`0xdead0000`); VirGL arm64 r1 never launched |
| Bliss 16.9.7 (Android 13) | arm64-v8a | WHPX | Installs only | `ndk_translation` F16C check; SIGILL if VEX exposed |
| Bliss 16.9.7 | arm64-v8a | TCG, `-cpu max` | Login reached — tutorial flow to `BattleScene` setup (Rank B + Rank D) | TCG load times (~15 min title LOADING); WHPX arm64 blocked upstream |

**Rank D achieved on Bliss 16/TCG (2026-12-11, fresh install).** Guest-log evidence: `TopLoginRequest:requestCompleted` + `NetworkManager:EndTopLogin` (guest 18:39:44), then the scene chain `TerminalScene` → `FollowerScene` → `PartyOrganizationScene` → `BattleScriptScene` → `BattleScene` + `StartBattle` + `BattleSetupRequest:requestCompleted` (guest 18:57:19). The operator tapped story SKIP + はい (host 19:10:34–19:11:24); the endpoint frame was TIPS LOADING with no crash/tombstone. Rank EX is **not** claimed: battle's first frame was not framed. Honest caveat: the Terminal home UI sat behind identical white transition frames, so progression rests on the logcat scene chain plus story/TIPS frames. A Play Integrity `requestIntegrityToken` ran during the download (17:48:30, callback 17:48:36) with no rejection dialog observed; no token success/failure claim. Existing-save transfer (引継ぎ) was **not** tested.

<details>
<summary>Full Phase 4 evidence (click to expand)</summary>

### Blockers fixed along the way

1. **Houdini 9 (Android-x86 9 only).** Its ISO ships a 0-byte
   `/system/lib/libhoudini.so` placeholder; `prepare-android.py` fetches
   `houdini9_y.sfs` and the harness pushes it into the guest, after which
   Houdini 9 loads (`Found /system/lib/libhoudini.so version 3`).
2. **Audio.** With no guest sound device,
   `AudioManager.PROPERTY_OUTPUT_SAMPLE_RATE` is null and FGO's CRIWARE init
   crashes (`Integer.parseInt(null)` → ART abort, ~7 s after launch).
   Attaching a silent-backend `intel-hda`/`hda-duplex` (default for Android
   boots; `--audio-device` overrides) fixes it.
3. **Immersive-mode cling.** `ImmersiveModeConfirmation` steals focus for
   the whole run. Suppression, seeded before launch:
   `settings put secure immersive_mode_confirmations confirmed` (literal
   string) plus `policy_control immersive.preconfirms=…`; if needed, a
   reactive GOT IT tap targets the glyph centre ~(617,202) @1024×768.
   BACK is a designed no-op on that window.

### Android-x86 9 — post-disclaimer stall

Disclaimer → black screen at ~90 s, persisting ≥12 min; taps reach the
game but it never advances. Evidence (Houdini 9): all-thread strace (103
threads), `/proc` snapshots and the SEIZE-based PC/stack sampler
(`tools/pcdump`) show UnityMain phasic (early samples in Houdini's
translation cache, later futex-parked) with Loading/CRI workers parked;
a network-filtered strace shows **zero game** network syscalls while
UnityChoreographer `recvfrom`s the vsync pipe every ~16.6 ms; `/proc/io`
`read_bytes` is unchanged between snapshots while `files/data` is empty.
Retest with enriched SSE gave an identical stall, so SSE-only CPUID gating
is ruled out (the `+AVX` variant remains queued). Conclusion: a local wait,
most consistent with an async-load completion signal lost under Houdini 9
vs Unity 6000.0.68f1 — a translator incompatibility, not a network problem.
The Houdini 12 transplant along the way was root-caused to a mangled
zip-archive symbol cluster (a fix changed the crash signature); full
chronology in [troubleshooting](docs/troubleshooting.md).

### Bliss 15 — download completes, title load crashes (ARM32)

Here Houdini ships in-system and the stall above disappears: disclaimer →
data-update prompt → **1.37 GB download completes (Rank C+)** → a
deterministic crash while loading the title screen on the graphics thread
(Rank B− attempted: title loading reached, title never rendered).

- `malloc(16777240) failed` → `std::bad_alloc` (one signature; an
  alternate was a null deref in `libhoudini.so`), independent of guest RAM
  (6/8/10 GiB).
- An adb-root `/proc` capture at the crash window confirms **32-bit VA
  exhaustion**: VmSize 3.65 GiB of the 4 GiB space; RSS 2.0 GiB.
- **`--smp 2`** (R4a), **low-RAM cmdline** (R4c), **low-RAM initrd** (R5)
  and the **screen-quality launch args** (R6) were all ruled out or
  uninterpretable; each left the VA wall unchanged. Details in
  [optimization.md](docs/optimization.md) and
  [troubleshooting.md](docs/troubleshooting.md).
- **Job-worker canary:** `-job-worker-count 0` was parsed live and halved
  the post-download VA burst, but did not create headroom (already in the
  fatal envelope). Next run R7: `-systemallocator -job-worker-count 0`.
- The arm64 bundle on this guest: bare `qemu64` dies instantly
  (`0xdead0000`, Houdini64 CPU-feature gate). The **exact load-bearing CPU
  string** is
  `qemu64,+ssse3,+sse4.1,+sse4.2,+popcnt,+aes,+pclmulqdq` (do not trim).
  With it: Rank B at title (2026-12-11 21:57), then **Rank EX r4** —
  login 22:27:32, `BattleScene` 22:28:18, tutorial battle entered and
  combat resolved (enemy HP 100,000 → 92,713; Saber NP 0% → 5%).
  Measured at title: median present interval 32.711 ms = **30.57 FPS**,
  census 1.454 cores / UnityMain 0.415; battle dwell 30.57 FPS (col2) /
  28.65 (col3), census 2.711 cores / UnityMain 0.729.
  **Attack animation (r5/r6):** r5 period-avg **8.83 FPS (113.2 ms)**,
  tail-median 13.10, full-window median 18.3; r6 same-session baseline
  period 7.34 FPS (136.2 ms) / median 11.46. Zero frames ≤20 ms → never
  at the cap during combat; raster/CPU-bound, not vsync-bound.
  **VirGL arm64 r1 never launched** ("Unable to initialize the Unity
  Engine Graphics API"), with 52× SET_SCANOUT (ctrl `0x103` / error
  `0x1203`); QEMU exited `0xc0000005`. See
  [optimization.md P4](docs/optimization.md).

### Bliss 16 — x86_64 guest; arm64 bundle needs TCG on this host

Bliss 16 is an x86_64 BlissOS guest (Android 13); the arm64-v8a bundle runs
through `libndk_translation` 0.2.3. Under WHPX it aborts in a Unity job
worker (`CHECK failed: HostPlatform::kHasF16C`); exposing
`+f16c/+sse4.2/+avx/+xsave` only moves the failure to a SIGILL at the
translator-emitted VEX F16C convert (`ConvertF16F32+15`). The post-fix Weil
binary already contains the XSAVE fixes and still SIGILLs identically:
Bliss 16/WHPX is closed until an upstream `#4196`-class fix lands.

Under **TCG** (`--accel tcg --cpu max`) the same bundle runs cleanly, but
slowly (64-bit process, VmSize ~37 GiB, so no VA wall). The 2026-12-11
classification run resumed a 77.4% download checkpoint via
`--skip-install` (first full exercise of `--skip-install` and of
`--snapshot-before-shutdown`): download → 100% by 18:35:33, ~15 min title
LOADING, title rendered host 18:50:04 (guest clock lags ~13–14 min), touch
verified, title RSS 2.65 GiB. Login and the scene chain are above. Rank EX
was not assessed (endpoint still TIPS-loading). Snapshots on
`bliss16-data.qcow2`: `bliss16-tcg-max-smp4-8192` (boot, 5.81 GiB),
`bliss16-download-…` (77%, 7.58 GiB), `bliss16-title-…`, `bliss16-login-…`,
`bliss16-downloaded-…` (the last two via `--snapshot-before-shutdown`);
restore measured 26 s vs ~3 min cold. See
[snapshots.md](docs/snapshots.md).

### Attempted and discarded

- **`HWC=drmfb GRALLOC=gbm` on Bliss 15** (candidate low-VA graphics
  profile): the guest never reaches `boot_completed` — graphics init
  wedges with no usable DRM device on QEMU std-VGA. Not viable.

### Diagnostics tooling

<details>
<summary>Tooling notes (click to expand)</summary>

- `scripts/prepare-strace-guest.py` — Alpine strace/eu-stack + libs into
  `images/strace-guest/` (gitignored).
- `tools/pcdump` — SEIZE-based PC/stack sampler (static musl), needed
  because SIGQUIT dumps crash under Houdini and per-TID `eu-stack` attach
  is EPERM in the guest shell domain.
- `fgo-test` automatically runs network strace + PC sampling + root
  `/proc` snapshots (incl. smaps at 45 s / drive / late points);
  `--rounds N` shortens the late-observation phase.
- Serial-root diagnostics exist only on Android-x86 9 (Bliss has no
  console shell); the core install/launch/drive flow works on all guests.
- `scripts/input-probe.ps1` — host-side window-input probe: finds the QEMU
  SDL window, synthesizes clicks/drags/keys, reports pixel diffs; see the
  troubleshooting entry "Clicks in the SDL window do not reach the guest".

</details>

</details>

## Packaging

Goal: a double-clickable `zero-sail.exe` whose first run takes a user from a
clean checkout to a bootable FGO guest, without bundling anyone else's game
data. The **first-run UX half is implemented** (console wizard + checkpoint
commands in `src/launcher.rs`); **release packaging** (icon, portable zip vs
installer, signing) is planned/undecided — see
[docs/packaging.md](docs/packaging.md).

Implemented: `zero-sail setup` checks QEMU/adb/`HypervisorPlatform`, checks the
profile's kernel/initrd/ISO (offering to run the prep script), verifies your
FGO splits, and prints the exact next `fgo-test` command;
`zero-sail checkpoint save|list|restore` wraps the disk-file checkpoint
convention (`images/checkpoints/<name>.qcow2` + sha256 + metadata; `savevm`
is blocked on WHPX, so these are disk files, not internal snapshots). Both are
CI-friendly via `--guest`/`--apk-dir`/`--yes`.

Release build: `cargo build --release` → `zero-sail.exe`. The first-run UX is
a console wizard (not a GUI shell); `zero-sail help` lists the `setup` /
`checkpoint` entries.

## Non-goals

No bypassing Play Integrity / anti-tamper, no redistributing FGO or Android
images, no modifying the game. Use only with your own account/APK at your own
risk — emulators are unsupported by the publisher.

## License

Dual-licensed under MIT OR Apache-2.0 (`LICENSE-MIT` / `LICENSE-APACHE`;
`Cargo.toml` declares the same). This covers the Zero Sail code only:
QEMU is an external process we launch (its own GPL terms apply to it),
guest images are downloaded under their own licenses, and FGO itself is
user-supplied and not covered — see Non-goals above.
