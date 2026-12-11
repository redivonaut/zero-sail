# Zero Sail (zero-sail) — research prototype

A Rust supervisor/launcher exploring how far the Fate/Grand Order Android APK
gets under a general-purpose emulator on PC — and exactly where/why it blocks.
Windows-first (QEMU `whpx` accelerator), portable to Linux (`kvm`) and
macOS (`hvf`) later. Not a finished product; see the tiers below.

## Status

- [x] **Phase 0 — hardware probe** (`src/probe.rs`): OS/arch, CPUID-based
      virtualization detection (AMD SVM / nested paging, Intel VMX), memory,
      disks, recommended QEMU accelerator.
- [x] **Phase 1 — QEMU supervisor** (`src/supervisor.rs`): locate
      `qemu-system-x86_64`, build launch args, dry-run `plan`, and `smoke`
      (spawn QEMU under WHPX with no guest, QMP status/version check, clean
      quit).
- [x] **Phase 2a — tiny Linux boot** (`boot-linux`): boot an Alpine
      `linux-virt` kernel + BusyBox initramfs (`scripts/prepare-linux-smoke.py`
      builds them into `images/`), capture the serial log, PASS iff the
      guest `/init` prints its sentinel marker and powers off. Proves guest
      code actually executes under WHPX/KVM/HVF.
- [x] **Phase 2b — Android boot** (`boot-android`): Android-x86 9.0-r2
      live-boots headlessly under WHPX (direct kernel boot + ISO CD-ROM,
      `scripts/prepare-android.py`; 16G qcow2 created on first run) and
      reaches `sys.boot_completed=1` over adb — **Tier S**. Key findings:
      `-cpu` must stay `qemu64` (`host`/`max` trip a WHPX XSAVE bug); the
      guest NIC (`wifi_eth`) never gets an IPv4 address and netd's policy
      routing ignores the main table, so the harness types setup commands
      into the root serial-console shell over a TCP socket (static
      10.0.2.15, routes into `legacy_*`/`1004` tables, adbd on TCP 5555).
- [x] **Phase 3 — display + input**: SDL window (`--window` on
      `boot-android`/`fgo-test`/`smoke`; verified via `smoke --window`),
      plus headless QMP screendumps + adb `input` driving, which remains
      the automated research path. VNC not implemented.
- [x] **Phase 2c — persistent `/data`** (`DATA=/dev/sda1`): the initrd
      mounts `DATA=` verbatim and never formats, so on first use the harness
      boots the Phase 2a Alpine guest as a one-shot formatter
      (`zero-sail-format-data` cmdline token): it insmods `sd_mod.ko`,
      hand-writes an MBR (single Linux partition at sector 2048), formats
      ext4 with real e2fsprogs `mke2fs`, and powers off. Later boots detect
      the ext4 superblock (host-side `qemu-img dd` read) and reuse the disk
      untouched — apps/settings/downloads now persist across runs.
- [ ] **Phase 4 — FGO investigation** (`fgo-test`): install the user-supplied
      FGO splits, launch, classify from screendumps + logcat.
      **Result so far: Tier A solid wherever the bundle launches; Tier C
      (1.37 GB download completes) on Bliss 15 ARM32, download under way
      (79.1% observed) on Bliss 16 under TCG; Tiers B/D not yet
      reached on any guest.** Details and evidence:
      [Phase 4 results](#phase-4-results-so-far) below.
- [ ] **Phase 5 — packaging / first-run UX** (planned): a release
      `zero-sail.exe` (`cargo build --release`, already verified) with a
      first-run flow that checks prerequisites, prepares a guest image,
      installs the user's own FGO splits, and snapshots a checkpoint
      after the in-game download. See [Packaging (planned)](#packaging-planned).

## Phase 4 results so far

FGO v2.141.1, from user-supplied splits in `images/fgo/` (never committed).
Normal flow: Type-Moon logo → fiction disclaimer → CONNECTING → data-update
dialog (1.37 GB) → title → login/tutorial.

| Guest | Bundle | Accelerator | Furthest reached | First blocker |
|---|---|---|---|---|
| Android-x86 9.0-r2 | armeabi-v7a | WHPX | Disclaimer (Tier A) | Post-disclaimer stall, see below |
| Bliss 15.9.2 (Android 12) | armeabi-v7a | WHPX | Download complete (Tier C) | Title-load crash: 32-bit VA exhaustion |
| Bliss 15.9.2 | arm64-v8a | WHPX | Installs only | Instant SIGSEGV `0xdead0000` in UnityMain |
| Bliss 16.9.7 (Android 13) | arm64-v8a | WHPX | Installs only | `ndk_translation` F16C check; SIGILL if VEX exposed |
| Bliss 16.9.7 | arm64-v8a | TCG, `-cpu max` | Connecting → data-update dialog, downloading (79.1% observed) | Just slow; title/login not yet classified |

Tier D (login) has not been reached on any guest. Play Integrity token
requests already fail in-guest; a clean documented rejection there counts
as Tier D.

### Blockers fixed along the way

1. **Houdini 9 (Android-x86 9 only).** The ISO ships a 0-byte
   `/system/lib/libhoudini.so` placeholder and `enable_nativebridge` only
   loops mounting `houdini9_y.sfs` from `/data/media/0/arm/`. The harness
   fetches that sfs (`scripts/prepare-android.py`, still-live
   `dl.android-x86.org` endpoint), pushes it into the guest, and Houdini 9
   loads (`Found /system/lib/libhoudini.so version 3`).
2. **Audio.** With no guest sound device,
   `AudioManager.PROPERTY_OUTPUT_SAMPLE_RATE` is null and FGO's CRIWARE
   init crashes (`Integer.parseInt(null)` → ART abort, ~7 s after launch).
   Attaching a silent-backend `intel-hda`/`hda-duplex` (default for Android
   boots; `--audio-device` overrides) fixes it.
3. **Immersive-mode cling.** `ImmersiveModeConfirmation` (system_server)
   steals focus all run. Suppression: `settings put secure
   immersive_mode_confirmations confirmed` (literal string) plus
   `policy_control immersive.preconfirms=…`, seeded before launch; reactive
   GOT IT tap targets the glyph centre ~(617,202) @1024×768. BACK is a
   designed no-op on that window. (This guest also has no ARM64 bridge —
   `abilist64=x86_64` only — so the arm64 bundle fails `NO_MATCHING_ABIS`
   there, as expected.)

### Android-x86 9 — post-disclaimer stall

Disclaimer → black screen at ~90 s, persists ≥12 min; taps reach the game
but it never advances. Evidence (Houdini 9):

- All-thread strace (103 threads, 30 s), `/proc` snapshots, and the
  SEIZE-based PC/stack sampler in `tools/pcdump`.
- UnityMain spins in a tight guest-code loop in Houdini's translation
  cache (stack returns into libunity/IL2CPP) while Loading/CRI workers sit
  futex-parked.
- **Zero** network syscalls and zero file reads in the stall window.
  Guest DNS/connect/TLS to `game.fate-go.jp`/`data.fate-go.jp` works from
  the shell; the game's own sockets connect, then are abandoned.
- Conclusion: a local wait, most consistent with an async-load completion
  (futex/atomic signal) lost under Houdini 9 vs Unity 6000.0.68f1 — a
  translator incompatibility, not a network problem. (Play Asset Delivery
  was ruled unlikely: no asset-pack splits in the XAPK, no PlayCore classes.)

### Bliss 15 — download completes, title load crashes (ARM32)

Houdini is in-system here, and the stall above disappears: disclaimer →
data-update prompt → **1.37 GB download completes (Tier C)** → deterministic
crash while loading the title screen on the graphics thread:

- `malloc(16777240) failed` → `std::bad_alloc` (fallback signature: null
  deref in `libhoudini.so`), independent of guest RAM (6/8/10 GiB).
- adb-root `/proc` capture at the crash window confirms **32-bit VA
  exhaustion**: VmSize 3.65 GiB of the 4 GiB VA space, RSS 2.0 GiB
  (2.2 GiB was already mapped at the Android-x86 stall point).

The arm64 bundle here installs but crashes instantly (SIGSEGV
`0xdead0000`, UnityMain).

### Bliss 16 — ARM64 needs TCG on this host

Bliss 16's bridge is `libndk_translation` (not Houdini). Under WHPX the
arm64 bundle aborts in a Unity job worker:
`CHECK failed: HostPlatform::kHasF16C`. Exposing
`+f16c/+sse4.2/+avx/+xsave` via `-cpu` converts that to SIGILL at the F16C
convert itself — VEX execution is broken under WHPX on this host (same
XSAVE limitation as the Phase 2 `host`/`max` crashes).

Under **TCG** (`--accel tcg --cpu max`) the same bundle runs cleanly:
disclaimer → CONNECTING → cache-clear/data-update dialogs, no crashes,
64-bit process at VmSize ~37 GiB — no VA wall. It is only slow
(software emulation of an already-translated workload), so classification
needs long runs (`--rounds` in the dozens; late-phase taps alternate
centre / data-update START button so late dialogs still get tapped).
To avoid paying the cold-boot cost every run, a booted guest can be
snapshotted (`--snapshot-after-boot <tag>`, internal qcow2 `savevm`,
5.81 GiB VM state) and restored with `--loadvm <tag>`: measured restore
`waited 26s` to `boot_completed=1` vs ~3 min cold. Restore reverts the
disk to the snapshot point, so post-snapshot installs/downloads are
redone — the snapshot saves boot time, not game progress.
`--snapshot-before-shutdown <tag>` checkpoints at the end of a run
(e.g. post-download) for the same kind of restore. Keyguard unlock now
also sends a swipe-up, which snapshot-restored Bliss 16 guests need.

### Attempted and discarded

- **`HWC=drmfb GRALLOC=gbm` on Bliss 15** (candidate low-VA graphics
  profile): the guest never reaches `boot_completed` — graphics init
  wedges with no usable DRM device on QEMU std-VGA. Not viable.

### Diagnostics tooling

- `scripts/prepare-strace-guest.py` — Alpine strace/eu-stack + libs into
  `images/strace-guest/` (gitignored).
- `tools/pcdump` — SEIZE-based PC/stack sampler (static musl). SIGQUIT
  dumps crash under Houdini and per-TID `eu-stack` attach is EPERM in the
  guest shell domain, hence this tool.
- `fgo-test` automatically runs network strace + PC sampling + root
  `/proc` snapshots (incl. smaps at 45 s / drive / late points);
  `--rounds N` shortens the late-observation phase.
- Serial-root diagnostics exist only on Android-x86 9 (Bliss has no
  console shell); the core install/launch/drive flow works on all guests.

## Packaging (planned)

Planned, not implemented. Goal: a double-clickable `zero-sail.exe` on
Windows whose first run takes a user from a clean checkout to a
bootable FGO guest, without bundling anyone else's game data.

Intended first-run flow:

- **Prerequisite checks** — QEMU (`qemu-system-x86_64`), `adb`
  (platform-tools), and on Windows the `HypervisorPlatform` feature,
  each with a pointer to install/enable it if missing (see
  [Prerequisites](#prerequisites-phase-1) below for the checks that
  already exist).
- **Guest image preparation** — run the existing host-side prep
  scripts (`scripts/prepare-android.py` / `prepare-bliss.py`)
  automatically to download/verify/extract the chosen guest ISO into
  `images/`, and create the persistent ext4 `DATA=` qcow2 disk.
- **Your own FGO splits** — the user supplies their own FGO splits
  (exact picker UX undecided: file picker, drag-and-drop, or both).
  Splits are never bundled or downloaded by Zero Sail.
- **Install + download, then checkpoint** — automated install and
  the in-game 1.37 GB asset download from official servers, with
  progress reporting, then a local checkpoint snapshot taken *after*
  the download completes. That snapshot holds only data the user
  downloaded on their own disk; it is explicitly not a shipped
  preload — redistributing FGO data is out of scope and downloaded
  assets are version-locked to the game build anyway.
- **Later launches** — restore the checkpoint/persistent disk as the
  fast path (cf. the existing `--snapshot-after-boot`/`--loadvm`
  restore: 26 s waited vs ~3 min cold boot on Bliss 16/TCG), with a
  cold boot as fallback if no valid checkpoint exists.

Release build: `cargo build --release` already produces
`zero-sail.exe` (~5 MB, tests 7/7). Still undecided/missing: app
icon, installer (or portable zip), and whether the UX is a GUI shell
or a console wizard driving the first-run steps above.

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
cargo run -- boot-android     # boot Android headless; PASS = adb sys.boot_completed=1
cargo run -- fgo-test         # Phase 4: install splits from images/fgo/armeabi_v7a,
                              # launch FGO, screendumps + logcat to images/fgo-test/
                              # (--rounds N shortens late observation; default 8)
python scripts/prepare-strace-guest.py  # fetch in-guest strace tools (+ build
                              # tools/pcdump per that script's docstring)
# Bliss guests (profiles built in; prep downloads+verifies+extracts):
python scripts/prepare-bliss.py            # Bliss 15.9.2 (Houdini bridge)
python scripts/prepare-bliss.py --version 16  # Bliss 16.9.7 (ndk_translation)
cargo run -- boot-android --guest bliss
cargo run -- fgo-test --guest bliss --rounds 6 --window  # --window: interactive SDL window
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
cargo test                    # unit tests (accel selection, QEMU args)
```

## Success tiers (what "done" means for research)

Listed in the order the game flow reaches them (download before title,
despite the B/C lettering):

- **S** — Android boots under this launcher
- **A** — FGO installs/launches (splash screen)
- **C** — Asset download progresses
- **B** — Title screen renders, touch input works
- **D** — Login reached (integrity/emulator checks may block here; a clean,
      documented rejection is a valid result)

## Prerequisites (Phase 1+)

- QEMU (`qemu-system-x86_64` on PATH, or set `ZERO_SAIL_QEMU` to its path)
- Android platform-tools (`adb`)
- On Windows: the `HypervisorPlatform` optional feature, checked elevated:

```powershell
Get-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform
```

## Non-goals

No bypassing Play Integrity / anti-tamper, no redistributing FGO or Android
images, no modifying the game. Use only with your own account/APK at your own
risk — emulators are unsupported by the publisher.
