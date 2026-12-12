# Development

## Build, test, run

```bash
cargo test                    # unit tests (accel selection, QEMU args)
cargo build --release         # release exe
cargo run -- probe            # human-readable hardware probe
cargo run -- probe --json     # machine-readable report
cargo run -- check-qemu       # locate QEMU + version
cargo run -- plan             # dry-run: print the QEMU command line
cargo run -- smoke            # spawn QEMU (no guest), QMP check, clean quit
cargo run -- smoke --window   # same, with an SDL window
cargo run -- help             # full CLI usage text
```

README records the release build as `zero-sail.exe` (~5 MB) — see
[Packaging](../README.md#packaging), which covers what is implemented
(first-run UX: `zero-sail setup` + `zero-sail checkpoint`, in
`src/launcher.rs`) and what is *not* built yet (icon, installer,
release process; still planned).

Guest runs follow the prep-then-run pattern; the full command list
(Bliss variants, snapshot examples, `--rounds`) is in
[README Usage](../README.md#usage). In short: run the guest's
`scripts/prepare-*.py` once (see [guests.md](guests.md#prep-scripts-host-side-into-images)),
then `cargo run -- boot-android [--guest ...]` or
`cargo run -- fgo-test [--guest ... --apk-dir DIR]`.

> **Tip — isolated target dir:** if a live `cargo run` guest session
> is in progress, point concurrent test/build commands at a separate
> target directory (e.g. set `CARGO_TARGET_DIR` to a scratch dir) so
> they do not contend with the running build's `target/`.

## Repo layout

| Path | What it is |
|---|---|
| `src/main.rs` | CLI: subcommand dispatch, flag parsing, per-subcommand `QemuConfig` defaults, `--guest` profiles. |
| `src/probe.rs` | Phase 0 hardware/OS probe and the pure, unit-tested `recommend_accel()`. |
| `src/supervisor.rs` | QEMU location/args (`QemuConfig::build_args`), QMP client, serial socket, adb driving (`AndroidSession`), `boot-linux`/`boot-android`/`fgo-test` flows, data-disk formatter trigger, snapshot hooks, in-harness diagnostics. |
| `src/launcher.rs` | Phase 5 first-run UX: the `setup` prereq/guest-prep/splits wizard and `checkpoint save/list/restore` (disk-file checkpoints with sha256 records; see [packaging.md](packaging.md)). |
| `tools/pcdump/` | Separate small Rust crate: SEIZE-based PC/stack sampler that runs *in the guest* (static musl build; see [troubleshooting.md](troubleshooting.md#diagnostic-tooling-pointers)). Not part of the main binary. |
| `scripts/prepare-linux-smoke.py` | Fetches the tiny Alpine/BusyBox guest into `images/`; the same initramfs doubles as the one-shot data-disk formatter. Also houses the APK fetch helpers reused by the strace prep. |
| `scripts/prepare-android.py` | Android-x86 9.0-r2 ISO + kernel/initrd, plus the Houdini 9 sfs. |
| `scripts/prepare-bliss.py` | Bliss 15.9.2 (default) / 16.9.7 (`--version 16`) ISO + kernel/initrd. |
| `scripts/prepare-strace-guest.py` | In-guest strace/eu-stack tools + libs into `images/strace-guest/`. |
| `scripts/input-probe.ps1` | Host-side window-input probe (PowerShell 5.1): finds the QEMU SDL window by title prefix, positions via `SetCursorPos` (exact on multi-monitor hosts), synthesizes clicks/drags/keys, verifies with before/after pixel diffs (see [troubleshooting.md](troubleshooting.md#clicks-in-the-sdl-window-do-not-reach-the-guest)). |
| `scripts/mouse-bridge.ps1` | Seamless mouse→touch bridge (PowerShell 5.1): a `WH_MOUSE_LL` hook swallows in-window clicks/wheel (QEMU never grabs/warps), maps client→guest px via `wm size` (override-aware), and injects `adb input tap`/`swipe` — quick tap, drag-swipe, timed hold (≥400 ms), wheel-fling scroll — plus click-to-focus (Alt + `SetForegroundWindow`). Auto-spawned alongside QEMU for `--window` runs (`--bridge`/`--no-bridge` override); patient startup (adb retry + window re-find) follows VM restarts. The working input path for FGO's touch-only UI (see [troubleshooting.md](troubleshooting.md#clicks-in-the-sdl-window-do-not-reach-the-guest)). |
| `scripts/parse-anim.py` | Parses SurfaceFlinger `--latency` ring captures into attack-animation frame intervals + FPS (drops zeros/>1000 ms, stitches runs across files, chronological); the metric behind the combat-animation figures: r5 attack-animation period-avg 8.83 FPS (113.2 ms) and tail-median 13.10; r6 same-session baseline period-avg 7.34 FPS (136.2 ms) and median 11.46. |
| `images/` | All generated/downloaded/user-supplied runtime files (gitignored, below). |
| `target/` | Cargo build output (gitignored). |

The `scripts/prepare-*.py` are **host-side prep only**: Python
(stdlib, using `curl` when available) run manually before a guest
boot. They are not embedded in `zero-sail.exe`; `zero-sail setup`
offers to run the profile's prep script (2026-12-12), and the planned
packaging flow would automate prep further (README,
[Packaging](../README.md#packaging)).

## `images/` policy

`.gitignore` excludes `/images/` (plus `*.qcow2`, `*.img`, `*.iso`,
`*.log`, `target/`). Concretely:

- Guest ISOs, extracted kernels/initrds, data disks, the Houdini sfs,
  and all run outputs (serial logs, screendumps, logcat/smaps/PC/
  strace captures) live under `images/` and are **never committed**.
- FGO splits are **user-supplied only**: Zero Sail never downloads or
  bundles them ("nothing proprietary is bundled or downloaded" —
  README). They sit under `images/fgo/` locally.
- The prep scripts *do* download official guest/tool images (guest
  ISOs, Alpine packages, BusyBox, Houdini sfs) — into `images/`
  only, following the pinned URLs/sizes in the scripts.

## Environment variables

| Variable | Meaning | Fallback |
|---|---|---|
| `ZERO_SAIL_QEMU` | Path to `qemu-system-x86_64(.exe)` | Legacy `FGO_EMU_QEMU`, then PATH, then common install dirs (`locate_qemu`) |
| `ZERO_SAIL_ADB` | Path to `adb(.exe)` | Legacy `FGO_EMU_ADB`, then PATH, then the WinGet Platform-Tools install on Windows (`locate_adb`) |

Legacy `FGO_EMU_*` names are honoured for compatibility. `check-qemu`
prints the same install hints when QEMU is not found.

## Code-style notes (evident from the tree)

- Rust edition 2021; the host binary depends only on `serde`,
  `serde_json`, and `sysinfo` (`Cargo.toml`).
- Pure-function cores with inline `#[cfg(test)]` unit tests beside
  them: `recommend_accel` in `probe.rs`, and `build_args` substring
  assertions (accel/memory/QMP, guest boot args, Android devices,
  `-loadvm` emission — and that the snapshot hooks emit *no* QEMU
  arg) plus ext-superblock magic detection in `supervisor.rs`.
- Comments record *why*, especially hard-won quirks: the WHPX XSAVE
  note on `qemu64`, the `qemu-img dd skip=` silent-empty-output
  workaround, the HMP-over-QMP `savevm` rationale, and why session
  shutdown walks powerdown → quit → kill.
- Supervisor flows accumulate a human-readable `steps` log and put
  evidence (serial-log tail, logcat highlights, screendump paths) in
  error messages rather than failing bare.
- Windows-first, portable accel names: `cfg!(windows)` branches pick
  `.exe` names and install paths, while accelerator selection stays
  `whpx`/`kvm`/`hvf`/`tcg` via `probe.rs`.
- Prep scripts share a shape: `argparse` with `--force` to re-download,
  reuse-if-present caching under `images/`, and pinned sizes/SHA-256
  where the upstream provides them.
