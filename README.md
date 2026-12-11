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
      *Current result (armeabi-v7a bundle, v2.141.1):* **Tier A reached, solid;
      Tier B blocked by a post-disclaimer stall (characterized below).**
      Installs (`Success`, `primaryCpuAbi=armeabi-v7a`), launches, and stays
      alive rendering its opening screen (Type-Moon logo + fiction
      disclaimer). Blockers found and fixed along the way:
      (1) the 9.0-r2 ISO ships only a 0-byte `/system/lib/libhoudini.so`
      placeholder and `enable_nativebridge` has no download code — it loops
      mounting `houdini9_y.sfs` from `/data/media/0/arm/`; the harness now
      fetches that sfs in `scripts/prepare-android.py` (official
      `dl.android-x86.org` endpoint, still live) and pushes it into the
      guest, after which Houdini 9 loads (`Found /system/lib/libhoudini.so
      version 3`). (2) With no guest sound device,
      `AudioManager.PROPERTY_OUTPUT_SAMPLE_RATE` was null and FGO's CRIWARE
      audio init crashed (`Integer.parseInt(null)` in `nativeRender` →
      ART abort, ~7 s after launch); attaching a silent-backend
      `intel-hda`/`hda-duplex` QEMU audio device (default for Android
      boots, `--audio-device` to override) fixed it — the game then runs
      past CRIWARE initialization. (3) The immersive-mode confirmation
      cling (system_server's `ImmersiveModeConfirmation`, not SystemUI)
      stole input focus all run; the correct suppression is
      `settings put secure immersive_mode_confirmations confirmed` (the
      literal string, not a package list) plus `policy_control`
      `immersive.preconfirms`, and the GOT IT button is at ~(617,202) —
      earlier taps at y≈261 missed below the bubble and BACK is a designed
      no-op there. The guest has no ARM64 bridge (`abilist64=x86_64` only),
      so the arm64 bundle is expected to fail `NO_MATCHING_ABIS`.
      *Stall characterization (Android-x86 9, disclaimer → black screen,
      ~90 s in, persists ≥12 min):* with the overlay fixed, taps reach the
      game but the screen goes black and never advances. Evidence from
      strace (all 103 threads, 30 s), `/proc` snapshots, and a ptrace
      PC/stack sampler (`tools/pcdump`, SEIZE-based): UnityMain executes a
      tight guest-code loop in Houdini's translation cache (RSP/stack return
      addresses in libunity + il2cpp frames) while the Loading/CRI worker
      threads sit futex-parked; the process makes **zero** network syscalls
      and zero file reads in the stall window (guest DNS/connect/TLS to
      `game.fate-go.jp`/`data.fate-go.jp` verified working from the shell;
      game sockets are established then abandoned). So the wait is local —
      most consistent with an async-load completion (futex/atomic signal)
      lost under Houdini 9 vs Unity 6000.0.68f1, i.e. a translator
      incompatibility rather than a network problem.
      *Bliss A/B (the stall disappears):* the same harness on BlissOS 15.9.2
      (Android 12, Houdini in-system; see Usage) renders the disclaimer,
      shows the data-update prompt, and **completes the 1.37 GB asset
      download (Tier C)** — then deterministically crashes during title
      loading in the graphics thread (`malloc(16777240) failed` →
      `std::bad_alloc`, or a null deref in libhoudini), independent of guest
      RAM (6/8/10 GiB): 32-bit VA exhaustion in the translated process —
      confirmed via adb-root `/proc` capture at the crash window
      (VmSize 3.65 GiB of the 4 GiB VA space, RSS 2.0 GiB; 2.2 GiB mapped
      already at the Android-x86 stall point). The arm64 bundle on Bliss installs but crashes instantly
      (SIGSEGV at 0xdead0000 in UnityMain); on Bliss 16 (ndk_translation
      bridge) it aborts on `CHECK failed: HostPlatform::kHasF16C`, and
      exposing F16C/AVX/XSAVE via `-cpu` turns that into SIGILL — VEX
      execution is broken under WHPX on this host, so ARM64 is not viable
      here yet. Under TCG (`--accel tcg --cpu max`) the same arm64 bundle
      on Bliss 16 runs cleanly through disclaimer → connecting → dialogs
      (F16C/VEX work under TCG; 64-bit process, VmSize ~37 GiB, no VA
      wall) — just slowly, so classification needs long late phases.
      Login (Tier D) was not reached; note Play Integrity token
      requests already fail in-guest.
      Diagnostics tooling: `scripts/prepare-strace-guest.py` fetches Alpine
      strace/eu-stack + libs into `images/strace-guest/`; `fgo-test` runs
      network strace + PC sampling + root `/proc` snapshots automatically
      (`--rounds N` shortens the late-observation phase). The serial-root
      diagnostics only exist on Android-x86 9 (Bliss has no console shell);
      the core install/launch/drive flow works on both.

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
# Bliss A/B guests (profiles built in; prep downloads+verifies+extracts):
python scripts/prepare-bliss.py            # Bliss 15.9.2 (Houdini bridge)
python scripts/prepare-bliss.py --version 16  # Bliss 16.9.7 (ndk_translation)
cargo run -- boot-android --guest bliss
cargo run -- fgo-test --guest bliss --rounds 6
cargo run -- fgo-test --guest bliss16 --apk-dir images/fgo/arm64_v8a
cargo test                    # unit tests (accel selection, QEMU args)
```

## Success tiers (what "done" means for research)

- **S** — Android boots under this launcher
- **A** — FGO installs/launches (splash screen)
- **B** — Title screen renders, touch input works
- **C** — Asset download progresses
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
