# User guide

A clean-Windows first run: install the prerequisites, prepare one guest
image, boot it once, then run `fgo-test` with your own FGO splits.
Result evidence, blockers and the rank scale live in the
[README](../README.md) — see
[Phase 4 results](../README.md#phase-4-results-so-far) — and this page
links there instead of restating them. Build/test commands and repo
layout are in [development.md](development.md); failure signatures are
in [troubleshooting.md](troubleshooting.md).

Rank terms below follow the [README rank scale](../README.md#rank-scale-what-done-means-for-research):
**S** Android boots, **A** FGO launches, **C** asset download
progresses, **B** title renders, **D** login reached, **EX** beyond
the standard scale (past Rank D, e.g. sustained gameplay). Bliss 16
under TCG reached both Rank B and Rank D on 2026-12-11 (see
[README Phase 4](../README.md#phase-4-results-so-far)).

Every step below is also checked interactively by the first-run
wizard **`zero-sail setup`** (QEMU/adb/HypervisorPlatform prereqs,
the guest profile's files with an offer to run the prep script, your
FGO splits, then the exact `fgo-test` command to run; `--guest` /
`--apk-dir` / `--yes` make it non-interactive for CI (a non-terminal
stdin does too; `--memory` does not).
After a run, **`zero-sail checkpoint save|list|restore|delete`** wraps
the disk-file checkpoint convention (`images/checkpoints/<name>.qcow2` +
sha256 records — not internal snapshots; `savevm` is
WHPX-blocked). save/restore need the guest shut down, and
restore/delete need `--yes` when stdin is not a terminal. See the
README [Packaging](../README.md#packaging) section and
[packaging.md §3](packaging.md).

## 1. Install prerequisites

### QEMU

Install QEMU so that `qemu-system-x86_64` is on PATH (or set
`ZERO_SAIL_QEMU` to its path — see
[development.md](development.md#environment-variables)).

On Windows, via WinGet:

```powershell
winget install -e --id SoftwareFreedomConservancy.QEMU
```

That package id is the commonly published WinGet id for QEMU
(verified against the WinGet package listing for
`SoftwareFreedomConservancy.QEMU`). If WinGet is unavailable, use the
QEMU download page named by `check-qemu` instead:
<https://www.qemu.org/download/#windows> — after a manual install, add
`C:\Program Files\qemu` to PATH, or set `ZERO_SAIL_QEMU`.

### Android platform-tools (`adb`)

```powershell
winget install --id Google.PlatformTools -e
```

This matches what the supervisor expects: `locate_adb()` searches the
WinGet package directory for a `Google.PlatformTools*` folder under
`%LOCALAPPDATA%\Microsoft\WinGet\Packages\...\platform-tools\` (see
[architecture.md](architecture.md#qemu-command-line-qemuconfigbuild_args)),
in addition to PATH and `ZERO_SAIL_ADB`/`FGO_EMU_ADB`.

### HypervisorPlatform (Windows WHPX)

WHPX, QEMU's Windows hardware accelerator, needs the
`HypervisorPlatform` optional feature. Check it in an elevated
PowerShell (the command recorded in the
[README prerequisites](../README.md#prerequisites-phase-1)):

```powershell
Get-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform
```

If it is not enabled, enable it from an elevated PowerShell:

```powershell
Enable-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform -All
```

This may need a reboot before WHPX works. TCG (software emulation)
does not need this feature, but the plain `boot-android` fast path
below expects the WHPX default.

### Verify the install

```bash
cargo run -- probe        # OS/arch, virtualization, recommended accel
cargo run -- check-qemu   # locate QEMU + version
cargo run -- plan         # dry-run: print the QEMU command line
```

`probe` also tells you which accelerator a run will default to
(`whpx` on Windows with virtualization; see
[architecture.md](architecture.md#accelerators-srcprobers)).

## 2. Prepare a guest image

Run the prep script for the profile you want, once. Each downloads
and extracts into `images/` (gitignored, never committed):

```bash
python scripts/prepare-linux-smoke.py   # tiny Linux guest; also the one-shot DATA= disk formatter
python scripts/prepare-android.py       # Android-x86 9.0-r2 (default profile)
python scripts/prepare-bliss.py         # Bliss 15.9.2 (Houdini bridge)
python scripts/prepare-bliss.py --version 16   # Bliss 16.9.7 (ndk_translation)
```

Profiles, per-guest kernel/initrd/ISO/data-disk paths and accel/CPU
constraints are tabulated in [guests.md](guests.md); prep-script
details are in [guests.md prep scripts](guests.md#prep-scripts-host-side-into-images).
On the first boot with a blank data disk, the supervisor runs the
formatter guest automatically and later boots reuse the disk
untouched (see
[architecture.md persistent DATA disk](architecture.md#persistent-data-disk-and-the-formatter)).

## 3. First boot only

Prove the guest boots before involving the game:

```bash
cargo run -- boot-android                 # default: Android-x86 9.0-r2
cargo run -- boot-android --guest bliss   # Bliss 15, if that is your profile
```

PASS is `sys.boot_completed=1` over adb (**Rank S**). Expected fast
path: the default accelerator on Windows is WHPX (hardware
virtualization), so this first boot should not need the long TCG
timeouts below. No WHPX minute count is recorded in the README/docs,
so none is promised here — wait for `boot_completed`, not for the
screendump or the boot logo. A logo appearing does not mean adbd is
reachable yet (see
[troubleshooting.md, adb not ready](troubleshooting.md#adb-not-ready-during-long-tcg-boots-normal)).

## 4. Put your FGO splits in place

Zero Sail never downloads or bundles FGO splits; you supply your own.
Extract your `.xapk` splits into a directory under `images/fgo/`,
named by ABI, matching the paths the README examples use:

```text
images/fgo/armeabi_v7a/    (default --apk-dir for fgo-test)
images/fgo/arm64_v8a/
```

Pick the directory that matches your guest's bridge (see
[guests.md ARM bridges](guests.md#arm-bridges)): armeabi-v7a for
Android-x86 9 and Bliss 15, arm64-v8a for Bliss 16.

`zero-sail setup` defaults `--apk-dir` to `images/fgo/arm64_v8a` for
every guest, so Android-x86 9 and Bliss 15 (armeabi-v7a) users must
pass `--apk-dir images/fgo/armeabi_v7a` to setup.

## 5. Run `fgo-test`

```bash
cargo run -- fgo-test
# Bliss 15 (armeabi-v7a), interactive SDL window:
cargo run -- fgo-test --guest bliss --rounds 6 --window
# Bliss 16 (arm64-v8a) — known-working form is TCG, which is slow:
cargo run -- fgo-test --guest bliss16 --apk-dir images/fgo/arm64_v8a --accel tcg --cpu max --rounds 30
```

Full command list is in [README Usage](../README.md#usage).
`--rounds N` shortens/lengthens the late-observation phase (default
8); slow TCG runs need many rounds. The supervisor installs the
splits, launches the game, drives the opening screens with taps over
adb, takes screendumps along the way, and captures logcat and smaps
at the end — what it captures automatically is listed in
[diagnostics.md](diagnostics.md#automatic-captures-in-fgo-test).

### Driving the window by hand

With `--window`, the QEMU SDL window takes mouse and keyboard once
grabbed: the **first click inside the window** grabs the pointer
(QEMU's standard click-to-grab; that click is consumed by the grab),
later clicks are taps — Android classifies the emulated mouse as a
mouse, where a click is a tap — and the pointer moves with the
mouse. **Ctrl+Alt+G** releases the grab so the cursor returns to the
desktop; clicking back in re-grab. `--no-grab` used to select a
seamless-cursor shape; QEMU 11.1/11.2 Windows builds drop mouse
button events in both of those
modes, so the flag is now a deprecated no-op and every windowed run
uses the click-to-grab shape (details and evidence:
[troubleshooting](troubleshooting.md)).

**Experimental touch path — `--usb-tablet` (windowed only, default
off).** Adds `-device qemu-xhci -device usb-tablet`: Bliss maps the
tablet to `touch.deviceType = touchScreen` (its shipped `.idc`), so
guest clicks arrive as real TouchEvents — which FGO's battle UI
requires (it ignores mouse-source input; live-proven 2026-12-12: a
delivered `BTN_MOUSE` click on a dialog button did nothing while an
`adb input tap` at the same coordinates worked). Treat it as
experimental, not a fix: on QEMU 11.1.0 Windows the
seamless-cursor-era tablet diagnostics dropped mouse button events
(the upstream `grab-on-tablet` fix is not in 11.1.0), and live Bliss
15 testing with the tablet shape booted slowly (~11 min vs ~5) and
crashed in the drive phase. The flag exists to test the classic
`-display sdl` + tablet combination; the click-to-grab shape above
remains the shipped path.

**Seamless mouse input — `scripts/mouse-bridge.ps1` (the working
touch path).** The `--usb-tablet` shape above is experimental and
unreliable on QEMU 11.1.0 Windows; the input path that actually
works for FGO is a host-side mouse bridge. Windowed `zero-sail`
runs (`--window`) auto-spawn it alongside QEMU — it waits for the
window and guest, so gestures work as soon as the game is up
(`--no-bridge` suppresses, `--bridge` forces even headless). To
attach one manually to an already-running VM:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\mouse-bridge.ps1 `
    -TitlePattern qemu -AdbSerial 127.0.0.1:5555
```

A `WH_MOUSE_LL` hook swallows mouse button and wheel events inside
the QEMU window — QEMU never grabs, the cursor never warps — passes
motion through (aim freely), converts client pixels to guest pixels
via `wm size` (override-aware), and injects real TouchEvents FGO's
Unity UI accepts (it ignores mouse-source `BTN_MOUSE`): a quick
press+release is `adb input tap`, a drag becomes `input swipe`, a
motionless hold ≥ 400 ms becomes a timed same-point swipe (long
press), and wheel notches are replayed as vertical touch-fling
swipes (scroll). The bridge
also re-creates click-to-focus (a synthetic Alt keypress unlocks
the Windows foreground lock, then `SetForegroundWindow`; fired only
for in-window clicks and skipped when the window is already
focused), so clicking the game both focuses it and taps — no
Ctrl+Alt+G, no title-bar clicking. User-verified 2026-12-12. See
[troubleshooting](troubleshooting.md#clicks-in-the-sdl-window-do-not-reach-the-guest)
for the button-drop evidence behind why this exists.

`scripts/input-probe.ps1` automates the same path for testing: it
finds the QEMU window by title prefix (case-insensitive `StartsWith`),
restores and focuses it, moves the cursor with `SetCursorPos` (raw
screen coordinates — exact on every monitor; the old SendInput
ABSOLUTE normalization mapped to the primary monitor on
multi-monitor hosts and was removed 2026-12-12), synthesizes
`click`/`drag`/`key` actions at fractional client coordinates
(`px:` prefix for client pixels), and captures before/after
client-area screenshots with pixel-diff percentages. Pair it with
`adb shell getevent -l` in the guest to watch the events land:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\input-probe.ps1 `
    -TitlePattern qemu -Actions 'click 0.5,0.5; drag 0.3,0.3 0.7,0.7 500'
```

## 6. What you will see

Normal flow recorded in the README: Type-Moon logo → fiction
disclaimer → CONNECTING → data-update dialog (1.37 GB) → title →
login/tutorial. Where a run actually stops depends on the guest;
see [Phase 4 results](../README.md#phase-4-results-so-far).

### The SDL window

With `--window`, an SDL window shows the guest display (the
supervisor still drives taps itself, over adb). **Do not close the
SDL window to stop a run**: closing it exits QEMU and can lose
in-progress download state. The clean stop is the supervisor's own
shutdown at the end of the run (see
[Stopping cleanly](#9-stopping-cleanly-and-the-partial-download-warning)).

### Lock screen

Bliss guests boot to a lock screen (Android-x86 9 does not). The
harness dismisses the keyguard after boot and again right before
launch: `wm dismiss-keyguard`, MENU keyevent, then a swipe-up
(`input swipe 512 720 512 250 400` at 1024×768). Snapshot-restored
Bliss 16 guests need that swipe — dismiss/keyevent alone did not
unlock there. Watch for the lock re-engaging during long installs;
the pre-launch repeat handles it. Details:
[troubleshooting.md, keyguard](troubleshooting.md#keyguard-lock-after-snapshot-restore).

### Disclaimer and data-update dialog

The fiction disclaimer is a static screen that advances on tap. The
data-update dialog follows: its START button is on the **right**
(the left button is Cancel); the harness taps it at about
`(0.64, 0.71)` of the display in the drive sequence and on alternate
late rounds, so a dialog that appears late on a slow guest is still
tapped.

### Download, LOADING, title and login

After START, the game shows its download progress (a `%` screen) for
the 1.37 GB data update, then a LOADING screen on the way to the
title. On Bliss 16/TCG the title rendered after a long LOADING screen
(about 15 minutes measured) and the fresh-install login completed
(TopLogin, then tutorial scenes); see
[README Phase 4](../README.md#phase-4-results-so-far). Other guests
top out earlier (Bliss 15: download complete, then a title-load
crash). Treat any long LOADING screen as a slow load in progress, not
a hang you need to fix — screendumps, logcat and smaps from the run
show which stage it is in (see [diagnostics.md](diagnostics.md)).

## 7. How long things take (measured, not promised)

Only measured numbers recorded in the README/docs are listed, with
their context. Label everything here circa/measured, not a promise:

| Thing | Measured | Context |
|---|---|---|
| TCG cold boot to `sys.boot_completed=1` | ~3 min (adbd first answered at 2m10s; `boot_completed=1` by ≤3m14s) | Bliss 16 TCG cold boot, 2026-12-11 measurements |
| Snapshot restore to `boot_completed=1` | 26 s (`waited 26s`) | Bliss 16 TCG restore vs ~3 min cold; same accel/cpu/smp/memory required — see [snapshots.md](snapshots.md#measured-numbers-bliss-16-tcg) |
| TCG in-game download | roughly 2–5%/min (circa estimate); ~1.8%/min measured on a resumed segment (77.4% → 100% in ~13 min) | Bliss 16 TCG run, 2026-12-11 — the ~1.8%/min figure is a resumed segment, not a cold 0–100% run; neither is a promise ([optimization.md](optimization.md#baseline-tuple-and-measured-numbers)) |
| WHPX runs | native-speed (hardware virtualization) | No minute counts recorded in README/docs; none are claimed here |

Snapshot restore reverts the disk to the snapshot point, so a
boot snapshot saves boot time, not game progress — installs and
downloads after that point are redone. See
[snapshots.md](snapshots.md#what-restore-does-to-the-disk).

## 8. Where outputs go

Everything generated lands under `images/` (gitignored):

- `images/fgo-test/` — `fgo-test` screendump frames (`fgo-launch-*`,
  `fgo-drive-*`, `fgo-late-*`), `fgo-logcat.txt`, and the smaps/maps,
  PC, strace and stall-snapshot captures when produced. Naming and
  phases: [diagnostics.md frame naming](diagnostics.md#run-outputs-and-frame-file-naming).
- `images/android-boot.log` — serial log, **overwritten each run**
  (the previous run's log is removed at session start; the formatter
  has its own `images/format-data.log`). Caveats:
  [diagnostics.md serial log](diagnostics.md#serial-log-caveats).
- `images/android-boot.png` — default screendump from `boot-android`.
- Data disks, per profile: `images/android-data.qcow2`,
  `images/bliss-data.qcow2`, `images/bliss16-data.qcow2` — see
  [guests.md profile table](guests.md#profile-table). Completed
  downloads persist on the profile's DATA disk across runs.

## 9. Stopping cleanly and the partial-download warning

Let the supervisor finish its rounds. Its shutdown is ordered:
ACPI powerdown over QMP, then QMP `quit`, then kill as a last resort
(see [architecture.md driving the guest](architecture.md#driving-the-guest)).
Closing the SDL window, or otherwise killing QEMU mid-run, is not
that clean stop.

Partial downloads do not resume: in observed runs, an interrupted
download **restarts from 0%** on the next attempt. A download that
completed before a clean stop **does persist** on the DATA disk
across later cold boots of the same profile — unless you restore an
earlier snapshot, which reverts the disk to the snapshot point
(see [snapshots.md](snapshots.md#what-restore-does-to-the-disk)).
If you want a post-download checkpoint, `--snapshot-before-shutdown`
captures one at the end of a run. The host-side disk-file checkpoint
convention (`images/checkpoints/<name>.qcow2` + sha256 + metadata
record, the layout the 2026-12-11 checkpoints established) is
wrapped by `zero-sail checkpoint save|list|restore|delete` — see
[snapshots.md](snapshots.md) and the README
[Packaging](../README.md#packaging) section. Shut the guest down
first: save/restore check the disk's write lock and refuse it while a
running guest holds it. restore/delete confirm interactively and need
`--yes` when stdin is not a terminal. restore keeps a `.bak` of the
current disk; a later restore overwrites that `.bak`.

## See also

- [README Usage](../README.md#usage) — every command form.
- [Guests](guests.md) — profiles, bridges, accel/CPU constraints.
- [Snapshots](snapshots.md) — boot/restore/checkpoint flags.
- [Troubleshooting](troubleshooting.md) — recorded failure signatures.
- [Diagnostics](diagnostics.md) — captures, manual adb commands, in-guest tools.
- [FAQ](faq.md) — limitations, including save/login status.
