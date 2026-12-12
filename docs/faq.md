# FAQ and known limitations

Honest answers and limits, based only on what the README and docs
record. Evidence lives in
[README Phase 4 results](../README.md#phase-4-results-so-far); first
run steps in [user-guide.md](user-guide.md); failure signatures in
[troubleshooting.md](troubleshooting.md).

## Why not the Android Studio emulator or a real phone?

Different tools, different jobs. Zero Sail's stated goal is a
QEMU-supervised research launcher on PC that records precisely how
far the FGO APK gets under a general-purpose emulator — and exactly
where and why it blocks (see the
[README TL;DR](../README.md#tldr)). Classification evidence
(screendumps, logcat, smaps, PC samples) is the product here. An
official development emulator or your own phone may well be the
right tool for development or for normal play; this project neither
replaces them nor makes claims about them. On a phone or official
emulator the publisher-supported path is their own — Zero Sail
exists to study behaviour under QEMU on a PC, where the supervisor
controls and observes the whole guest.

## Can I play my save? Will login work?

Partly reached on a fresh install — but your save is not promised.
**Rank D (login) was reached on Bliss 16 under TCG (2026-12-11):**
the guest log shows `TopLoginRequest:requestCompleted` +
`NetworkManager:EndTopLogin` (guest 18:39:44) and the tutorial flow
through to `BattleScene` setup, with Rank B (title rendered, touch
verified) reached earlier in the same run (see
[README rank scale](../README.md#rank-scale-what-done-means-for-research)
and [Phase 4 results](../README.md#phase-4-results-so-far)). Rank EX
was not assessed on that run — its endpoint was still TIPS LOADING
into battle. Rank EX was reached on Bliss 15 arm64 under WHPX
(2026-12-11 r4: tutorial battle entered and combat resolved,
tutorial only). What is **not** recorded: existing-save transfer
(引継ぎ) was not tested on either run (the TCG run was a fresh
install's first login), so there is no save-playing claim to make.
On Play Integrity: a
`requestIntegrityToken` ran during the download (guest 17:48:30,
callback 17:48:36); no integrity rejection dialog was observed and
`TopLogin` still completed — no token success/failure claim beyond
that. No promises beyond the recorded fresh-install result.

Project non-goals that bound any answer here: no bypassing Play
Integrity / anti-tamper, no redistributing FGO or Android images,
no modifying the game; use only with your own account/APK at your
own risk, since emulators are unsupported by the publisher. See
[README non-goals](../README.md#non-goals).

## Why is TCG so slow? What FPS should I expect?

TCG is QEMU's software CPU emulation: it works without hardware
virtualization, but every guest instruction is translated
(BLISS 16's arm64 workload is already translated once by
`ndk_translation`, then emulated again by TCG — see
[README Bliss 16](../README.md#bliss-16--x86_64-guest-arm64-bundle-needs-tcg-on-this-host)).
Software emulation of an already-translated workload is simply
slow; the recorded consequences are minutes-long cold boots and a
download measured at roughly 2–5%/min on 2026-12-11 (circa, not a
promise — see [user-guide timings](user-guide.md#7-how-long-things-take-measured-not-promised)).

On FPS: **60 fps is not a target on this stack**, and loading/static
screens do not measure gameplay. The measured `gfxinfo` example
(recorded in [diagnostics.md](diagnostics.md#gfxinfo-and-frame-time-readings))
is from loading screens: 5 frames, median 1000 ms frame time. The
opening disclaimer screen is static (identical frames over
12 s–45 s), so frame counts there measure how often a static screen
is submitted, not how gameplay renders. Gameplay FPS is recorded
only for Bliss 15 arm64/WHPX, which reached battle gameplay: dwell
median **30.57 FPS** (32.711 ms), attack animation period-avg
**8.83 FPS** r5 (113.2 ms) vs **7.34 FPS** same-session baseline r6
(136.2 ms), tail-medians 13.10 / 11.46. TCG has no gameplay FPS
number yet; details in
[README Phase 4 results](../README.md#phase-4-results-so-far).

Why not just use WHPX (the fast path) for Bliss 16? On the tested
host it is blocked: under WHPX the arm64 bundle aborts in
`libndk_translation`'s F16C check (`HostPlatform::kHasF16C`), and
exposing F16C/VEX features via `-cpu` only changes that to SIGILL
at the F16C convert — VEX execution is broken under WHPX on this
host (the same XSAVE limitation behind the `-cpu host` crashes).
WHPX runs are native-speed where they work (Android-x86 9, Bliss
15), but Bliss 16 arm64 needs the TCG form. Details:
[troubleshooting.md F16C](troubleshooting.md#ndk_translation-khasf16c-abort-and-sigill-with-vex-bliss-16)
and [guests.md accel constraints](guests.md#accel--cpu-constraints).

## Why does an interrupted download restart from 0%?

Observed behaviour, stated as such: in recorded runs, a download
interrupted before completion (run stopped, guest killed) started
again from 0% on the next attempt — there was no resume. A download
that **completed** before a clean stop persists on the profile's
persistent DATA disk across later cold boots (apps, settings and
downloads live there; see
[architecture.md](architecture.md#persistent-data-disk-and-the-formatter)).
Two practical consequences:

- Let runs stop cleanly (supervisor shutdown, not closing the SDL
  window) if you want an in-progress download finished rather than
  restarted — see
  [user-guide stopping cleanly](user-guide.md#9-stopping-cleanly-and-the-partial-download-warning).
- Restoring a snapshot reverts the disk to the snapshot point, so a
  completed download newer than the snapshot is discarded by a
  restore. Snapshots save boot time, not in-progress progress;
  checkpoint *after* completion with `--snapshot-before-shutdown`
  if you want the completed state kept. See
  [snapshots.md](snapshots.md#what-restore-does-to-the-disk).

## Do snapshots and downloads survive a game update?

No. Downloaded assets are version-locked to the game build they
were downloaded for (the README
[packaging notes](../README.md#packaging) state this
explicitly), and a snapshot holds the disk — including the game
data — exactly as it was at capture time. After a game update the
recorded guidance is: redo the install/download on the new build,
then take a fresh checkpoint. Do not expect a pre-update data disk
or snapshot to carry across an update, and do not treat any
checkpoint as a distributable preload: redistributing FGO data is
out of scope, and a checkpoint holds only data downloaded on your
own disk, for your own build.

## Why is there no sound?

Silent by design. Android boots attach a silent-backend
`intel-hda`/`hda-duplex` audio device (`-audiodev none`) so that the
guest audio HAL enumerates an output device — without any sound
device, `AudioManager.PROPERTY_OUTPUT_SAMPLE_RATE` is null, and
FGO's CRIWARE init crashes about 7 s after launch
(`Integer.parseInt(null)` → ART abort). The silent device makes the
sample rate non-null; actual audible output is not part of the
setup.

If you override it away you get the crash back:
`--audio-device none` removes the device and reproduces the
CRIWARE null-sample-rate failure. See
[troubleshooting.md CRIWARE](troubleshooting.md#criware-crash-on-a-null-sample-rate-silent-intel-hda-default).

## What hardware is missing?

- **Sensors, camera, telephony:** the supervisor's QEMU config
  attaches no sensor, camera or telephony device (the attached
  devices are the kernel/initrd boot devices, CD-ROM, data disk,
  user-mode NIC and the silent audio device — see
  [architecture.md QEMU command line](architecture.md#qemu-command-line-qemuconfigbuild_args)).
  Anything in the game that expects those devices will not find
  them.
- **Software rendering only:** the Bliss profiles boot with
  `nomodeset HWACCEL=0` (software rendering; the default hardware
  path wants a real GPU — see
  [guests.md profile table](guests.md#profile-table)). There is no
  GPU passthrough in the recorded set-up.
- **Display/input limits:** SDL `--window` plus headless QMP
  screendumps and adb `input` taps are implemented, with an
  automatic loopback VNC/RFB screendump fallback (`5269df8`) when
  QMP returns `no surface` (egl-headless observability); interactive
  VNC display is not implemented (README Phase 3). An experimental
  `--usb-tablet` touch path (windowed only, default off) exists for
  the battle UI's touch requirement — see [README Status/Phase 3](../README.md#status)
  for its caveats.

## Is this affiliated with Aniplex or Delightworks?

No. Zero Sail is an independent research prototype. It is not
affiliated with, endorsed by, or connected to Aniplex or
Delightworks, and nothing proprietary is bundled or downloaded by
it: guest images come from their official sources via the prep
scripts, and FGO splits are user-supplied only (see
[development.md images policy](development.md#images-policy)).

## What is this project not?

A finished product, a supported way to play, or a bypass tool. It
does not bypass Play Integrity/anti-tamper, redistribute FGO or
Android images, or modify the game; emulators are unsupported by
the publisher, so any use is with your own account/APK at your own
risk. Full statement: [README non-goals](../README.md#non-goals).
Release packaging is also undecided — there is no released build,
icon or installer yet; see
[README packaging](../README.md#packaging) and
[CHANGELOG.md](../CHANGELOG.md).
