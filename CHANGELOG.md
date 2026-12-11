# Changelog

All notable changes to Zero Sail are recorded here, in
[Keep a Changelog](https://keepachangelog.com/) style, grouped by
theme under a single Unreleased section. There are no tagged
releases yet, so there are no version sections: this file is a
milestone log derived from the README Status list and the git
history (`git log --oneline`), not a release record. The release
process itself is still TBD — Phase 5 packaging (release binary,
icon, installer, first-run UX) is planned but undecided; see
[README Packaging (planned)](README.md#packaging-planned).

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
    `input` taps (Phase 3). VNC is not implemented.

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
    full classification-run use still pending.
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
    1.37 GB download completes on Bliss 15 ARM32 (Rank C+), followed
    by a deterministic title-load crash attributed to 32-bit
    virtual-address exhaustion (title screen never rendered);
    Bliss 16 arm64 under TCG progresses through disclaimer and
    CONNECTING into the data-update download (Rank C). Ranks B and D
    have not been reached on any guest; Bliss 16 title/login
    classification is still under way.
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
    PC/stack sampler. See [docs/diagnostics.md](docs/diagnostics.md).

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
