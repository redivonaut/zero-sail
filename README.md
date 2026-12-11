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
- [ ] **Phase 3 — display + input**: SDL window, screenshots via QMP.
      *Interim:* headless QMP screendumps + adb `input` driving already work
      and cover research needs; a live window (SDL/VNC) is still TODO.
- [ ] **Phase 4 — FGO investigation** (`fgo-test`): install the user-supplied
      FGO splits, launch, classify from screendumps + logcat.
      *Current result (armeabi-v7a bundle, v2.141.1):* **Tier A reached, solid.**
      Installs (`Success`, `primaryCpuAbi=armeabi-v7a`), launches, and stays
      alive rendering its opening screen (Type-Moon logo + fiction
      disclaimer). Two blockers were found and fixed along the way:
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
      past CRIWARE initialization. The guest has no ARM64 bridge
      (`abilist64=x86_64` only), so the arm64 bundle is expected to fail
      `NO_MATCHING_ABIS`. Next: tap-drive past the disclaimer toward the
      title screen (Tier B) and first asset download (Tier C); live
      `/data` is still tmpfs, so persistence (Phase 2c, `DATA=` disk) is
      queued before judging download capacity.

## Usage

```bash
cargo run -- probe            # human-readable report
cargo run -- probe --json     # machine-readable report
cargo run -- check-qemu       # find QEMU + version
cargo run -- plan             # dry-run: print the QEMU command line
cargo run -- smoke            # spawn QEMU (no guest), QMP check, clean quit
python scripts/prepare-linux-smoke.py   # fetch tiny Linux guest into images/
cargo run -- boot-linux       # boot it headless; PASS = serial-log marker seen
python scripts/prepare-android.py       # fetch Android-x86 9.0-r2 ISO + kernel/initrd
cargo run -- boot-android     # boot Android headless; PASS = adb sys.boot_completed=1
cargo run -- fgo-test         # Phase 4: install splits from images/fgo/armeabi_v7a,
                              # launch FGO, screendumps + logcat to images/fgo-test/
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
