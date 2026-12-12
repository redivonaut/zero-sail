# Compatibility

Tested-version facts from the README/docs record, plus the recorded
reference-host environment. Anything not listed as tested is **untested**
— do not read silence as support. Results per guest are in the
[README Phase 4 results](../README.md#phase-4-results-so-far) table;
this page does not restate blockers, it indexes them.

> Versions in §1 are the recorded test-environment versions for the
> reference host. They are not stated in the README/docs text, so
> re-verify on your own machine (`cargo run -- check-qemu` for QEMU,
> `adb --version` for platform-tools) before treating them as a
> requirement or a guarantee.

## 1. Host / tool versions (reference host)

| Component | Version / setting | Notes |
|---|---|---|
| QEMU | 11.1.0, build `e470268ff4` | `cargo run -- check-qemu` prints the located QEMU and its version on your machine. |
| adb (Android platform-tools) | 37.0.4 | Located via `ZERO_SAIL_ADB` / PATH / WinGet install; see [development.md](development.md#environment-variables). |
| Windows accelerator | `whpx` (Windows Hypervisor Platform / `HypervisorPlatform` feature) | The tested fast path on Windows; see [README Prerequisites](../README.md#prerequisites-phase-1). |
| Reference host CPU | AMD Ryzen 7 5700X3D | **XSAVE caveat (below)** — results on other CPUs may differ. |
| Linux accelerator | `kvm` | **Untested** — portable by design (`probe.rs` recommends it), no recorded guest runs. |
| macOS accelerator | `hvf` | **Untested** — portable by design, no recorded guest runs. |
| Software emulation | `tcg` | Tested only for the Bliss 16 arm64-v8a bundle (slow; see §3). |

### Host CPU caveat: WHPX + XSAVE (Ryzen 7 5700X3D reference host)

On the reference host, `-cpu host`/`max` trip a WHPX XSAVE bug
(`failed to get xsave state` / `Unexpected VP exit code 4`), so a
no-XSAVE-exposure `qemu64`-family `-cpu` is required for
`boot-android`/`fgo-test` under WHPX (the `bliss` profile default is
the enriched form; explicit `--cpu qemu64` overrides it), and Bliss
16's `ndk_translation`
F16C path is broken under WHPX (VEX execution broken; same XSAVE
limitation). Signatures and fixes:
[troubleshooting.md](troubleshooting.md#whpx-crashes-with--cpu-host-or-max-xsave--vp-exit)
and
[troubleshooting.md Bliss 16](troubleshooting.md#ndk_translation-khasf16c-abort-and-sigill-with-vex-bliss-16).
Other CPUs/QEMU builds may not show this — do not generalise either
way without a test run.

## 2. Guest versions

| Guest profile (`--guest`) | Guest version | Android | ARM bridge | Prep script |
|---|---|---|---|---|
| *(default)* | Android-x86 9.0-r2 | 9 | Houdini 9 (fetched sfs) | `scripts/prepare-android.py` |
| `bliss` | BlissOS 15.9.2 | 12 | Houdini (in-system) | `scripts/prepare-bliss.py` |
| `bliss16` | BlissOS 16.9.7 | Android 13 | `ndk_translation` | `scripts/prepare-bliss.py --version 16` |

Per-guest kernel append lines, paths, and accel/CPU constraints:
[guests.md](guests.md). Game under test: **FGO v2.141.1 (code 506)**,
from user-supplied splits in `images/fgo/` under the ABI directory in
[README Usage](../README.md#usage) — never bundled or downloaded by
Zero Sail.

## 3. Per-guest Rank results

Mirrors the [README Phase 4 table](../README.md#phase-4-results-so-far)
(FGO 2.141.1). "Furthest reached" is exactly as recorded there. On
Bliss 16/TCG the 2026-12-11 classification run reached **Rank B**
(title rendered, touch verified) and **Rank D** (login reached on a
fresh install: `TopLogin` completed, tutorial flow to `BattleScene`
setup; Rank EX not assessed). On Bliss 15 (ARM32) the furthest
recorded point remains Rank C+ (download complete) with Rank B−
attempted — title loading reached, title never rendered.

| Guest | Bundle | Accelerator | Furthest reached | First blocker | Evidence |
|---|---|---|---|---|---|
| Android-x86 9.0-r2 | armeabi-v7a | WHPX | Disclaimer (Rank A) | Post-disclaimer stall | [README: Android-x86 9 stall](../README.md#android-x86-9--post-disclaimer-stall) |
| BlissOS 15.9.2 (Android 12) | armeabi-v7a | WHPX | Download complete (Rank C+) | Title-load crash: 32-bit VA exhaustion | [README: Bliss 15 ARM32](../README.md#bliss-15--download-completes-title-load-crashes-arm32) |
| BlissOS 15.9.2 | arm64-v8a | WHPX, enriched default `-cpu` | Battle entered + combat resolved (Rank EX, 2026-12-11 r4) | Bare `qemu64` instant `0xdead0000` (missing SSE4.2-family gate); enriched string required — see [README: Bliss 15](../README.md#bliss-15--download-completes-title-load-crashes-arm32) |
| BlissOS 16.9.7 (Android 13) | arm64-v8a | WHPX | Installs only | `ndk_translation` F16C check; SIGILL if VEX exposed; 2026-12-11 retest with `-cpu qemu64,+ssse3,+sse4.1,+sse4.2,+popcnt,+aes,+pclmulqdq,+f16c,+xsave` (XSAVE exposed, no AVX) still fails: `Cannot process signal 4` (SIGILL) at `ConvertF16F32+15`, then SIGABRT in the Unity Job.Worker thread ~3 s after Unity init (logcat backtrace); install succeeded, FGO not launched/foregrounded — legacy-XSAVE-only does not rescue VEX F16C under WHPX on this host; Bliss 16 arm64 remains TCG-only here | [README: Bliss 16 / TCG](../README.md#bliss-16--x86_64-guest-arm64-bundle-needs-tcg-on-this-host) |
| BlissOS 16.9.7 | arm64-v8a | TCG, `-cpu max` | Login reached — tutorial flow to `BattleScene` setup (Rank B title rendered + Rank D login) | TCG load times (~15 min title LOADING; endpoint still TIPS LOADING into battle); WHPX arm64 blocked upstream | [README: Bliss 16 / TCG](../README.md#bliss-16--x86_64-guest-arm64-bundle-needs-tcg-on-this-host) |

Rank scale (S/A/C/B/D/EX, `+`/`−` modifiers): see
[README rank scale](../README.md#rank-scale-what-done-means-for-research).
A clean, documented Play Integrity rejection would count as Rank D;
the recorded Bliss 16 Rank D result is instead a completed
fresh-install login (existing-save transfer untested). A
`requestIntegrityToken` ran during that run's download; no integrity
rejection dialog was observed and `TopLogin` still completed — no
token success/failure claim beyond that.

### Explicitly untested combinations

- **Linux (`kvm`) × every guest** — untested.
- **macOS (`hvf`) × every guest** — untested.
- **TCG × Android-x86 9 / Bliss 15** — no recorded runs; TCG is only
  recorded for Bliss 16 arm64 (above) and for generic boot timing in
  [user-guide.md](user-guide.md#7-how-long-things-take-measured-not-promised).
- **Any QEMU/adb version other than §1, any guest version other than
  §2, any FGO version other than 2.141.1 (code 506)** — untested.
  The in-game download and game data are version-locked to the game
  build (see [README Packaging](../README.md#packaging-planned)).
- **WHPX × `-cpu host`/`max`** — tested and known-broken on the
  reference host (XSAVE, §1); untried elsewhere.

If you run an untested combination, please file an issue with the
evidence fields in
[`.github/ISSUE_TEMPLATE/bug_report.md`](../.github/ISSUE_TEMPLATE/bug_report.md)
(host, QEMU/adb versions, profile, accel/CPU/memory/smp, command line,
Rank reached) so this matrix can grow from evidence, not assumption.
