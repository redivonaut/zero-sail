# fgo-emu (research prototype)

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
      quit). Next: boot an actual guest.
- [ ] **Phase 2 — Android boot**: guest disk images, headless boot, `adb`.
- [ ] **Phase 3 — display + input**: SDL window, screenshots via QMP.
- [ ] **Phase 4 — FGO investigation**: install the APK (supplied by you),
      classify the outcome from logcat.

## Usage

```bash
cargo run -- probe            # human-readable report
cargo run -- probe --json     # machine-readable report
cargo run -- check-qemu       # find QEMU + version
cargo run -- plan             # dry-run: print the QEMU command line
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

- QEMU (`qemu-system-x86_64` on PATH, or set `FGO_EMU_QEMU` to its path)
- Android platform-tools (`adb`)
- On Windows: the `HypervisorPlatform` optional feature, checked elevated:

```powershell
Get-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform
```

## Non-goals

No bypassing Play Integrity / anti-tamper, no redistributing FGO or Android
images, no modifying the game. Use only with your own account/APK at your own
risk — emulators are unsupported by the publisher.
