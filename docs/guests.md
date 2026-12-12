# Guests

Guest selection is `--guest <name>` in `src/main.rs` (`guest_profile`).
Unrecognised names, or no `--guest`, select `android-x86`. All three
profiles use the same direct-kernel boot layout: kernel + initrd passed
to QEMU, the ISO attached as CD-ROM so the initramfs finds `system.sfs`,
and a per-guest qcow2 data disk on `DATA=/dev/sda1` (see
[architecture.md](architecture.md#persistent-data-disk-and-the-formatter)).
All paths below are overridable per run with `--kernel`, `--initrd`,
`--cdrom`, `--disk`, and `--append`.

## Profile table

| `--guest` | Kernel | Initrd | CD-ROM (ISO) | Data disk | Extra kernel append |
|---|---|---|---|---|---|
| `android-x86` (default) | `images/android-x86/kernel` | `images/android-x86/initrd.img` | `images/android-x86_64-9.0-r2.iso` | `images/android-data.qcow2` | *(none)* |
| `bliss` | `images/bliss/kernel` | `images/bliss/initrd.img` | `images/bliss-v15.9.2.iso` | `images/bliss-data.qcow2` | ` nomodeset HWACCEL=0` |
| `bliss16` | `images/bliss16/kernel` | `images/bliss16/initrd.img` | `images/bliss16-v16.9.7.iso` | `images/bliss16-data.qcow2` | ` nomodeset HWACCEL=0` |

The base append line built in `main.rs` for both `boot-android` and
`fgo-test` is:

```text
root=/dev/ram0 console=ttyS0,115200 loglevel=7 SETUPWIZARD=0 DATA=/dev/sda1<extra>
```

The Bliss extra (`nomodeset HWACCEL=0`) selects the software-rendering
profile: the `GuestProfile` doc comment in `main.rs` records that the
default HWC path wants a real GPU, so Bliss boots with modesetting and
hardware acceleration off.

## ARM bridges

How ARM APKs run on each x86 guest differs per profile:

| Guest | ARM bridge | Notes |
|---|---|---|
| Android-x86 9.0-r2 | None bundled — Houdini 9 sideload | The ISO's `/system/lib/libhoudini.so` is a 0-byte placeholder; the guest `enable_nativebridge` service loops mounting `houdini9_y.sfs` from `/data/media/0/arm/`. `scripts/prepare-android.py` fetches that sfs and the harness pushes it into the guest before launching ARM apps (`push_houdini_if_present` in `supervisor.rs`). |
| Bliss 15.9.2 | Houdini in-system | Bliss ships Houdini + libnb under `/system`, so no sideload is needed (per `scripts/prepare-bliss.py`). |
| Bliss 16.9.7 | `libndk_translation` | Not Houdini; see the accel constraint below and [README Phase 4](../README.md#phase-4-results-so-far). |

## Prep scripts (host-side, into `images/`)

- Android-x86 9.0-r2: `python scripts/prepare-android.py` — downloads
  the official ISO (SourceForge), extracts `kernel` + `initrd.img`,
  and fetches the Houdini 9 sfs. Re-running reuses the ISO unless
  `--force` is given.
- Bliss 15.9.2: `python scripts/prepare-bliss.py` — downloads the
  Gapps ISO (size and SHA-256 pinned in the script), extracts
  `kernel` + `initrd.img`.
- Bliss 16.9.7: `python scripts/prepare-bliss.py --version 16` — same
  flow for the 16.9.7 ISO.
- All guests: a blank data disk additionally needs the formatter
  guest from `python scripts/prepare-linux-smoke.py`, invoked
  automatically by the supervisor on first boot (architecture.md).

## Accel / CPU constraints

Defaults in `main.rs` for `boot-android` (4096 MB) and `fgo-test`
(8192 MB) are alike: machine `q35`, smp 4, accel from the probe
recommendation unless `--accel` overrides it, and a per-profile cpu
default seeded before `--cpu` parsing (`GuestProfile::cpu_default`):
bare `qemu64` for `android-x86` and `bliss16`, and — for `bliss`
(BlissOS 15) only — the enriched
`qemu64,+ssse3,+sse4.1,+sse4.2,+popcnt,+aes,+pclmulqdq` (still no
XSAVE/AVX/F16C exposure; `--cpu C` overrides any profile default
wholesale, and a pre-spawn note names the enriched default when it
applies). Two host-specific constraints recorded in the code and
README qualify those defaults:

- **`qemu64` (no XSAVE) is mandatory under WHPX on the tested
  host/QEMU build.** `-cpu host`/`max` trip a WHPX XSAVE bug
  (`failed to get xsave state` / `Unexpected VP exit code 4` once the
  guest uses XSAVE/AVX), while `qemu64` exposes no XSAVE and boots
  cleanly (comment in `main.rs`). Bliss 15 is the one exception to
  the *bare* form: its in-system Houdini64 dies instantly
  (`0xdead0000`, its translator `die()` CPU-feature gate) under bare
  `qemu64`, so the `bliss` profile default adds exactly the missing
  SSE4.1/SSE4.2/POPCNT/AES/PCLMULQDQ features (plus explicit `+ssse3`)
  — the arm64 bundle only gets past that gate with them. Those
  features are additive on the same `qemu64` base, so the WHPX XSAVE
  constraint is unchanged; `--cpu qemu64` restores the bare model
  explicitly (e.g. to reproduce the historical bare-default ARM32
  experiments). With that enriched default (validated live in r4
  with no explicit `--cpu`) the Bliss 15 arm64 bundle reached
  combat-resolved tutorial battle (**Rank EX**, 2026-12-11; title
  22:26:37, login 22:27:32, `BattleScene` 22:28:18 — see README
  Bliss 15). See
  [troubleshooting.md](troubleshooting.md#whpx-crashes-with--cpu-host-or-max-xsave--vp-exit).
- **Bliss 16's arm64 bundle needs TCG with `-cpu max`.** Under WHPX the
  `libndk_translation` path aborts on its F16C check
  (`HostPlatform::kHasF16C`), and exposing F16C/VEX features via `-cpu`
  only changes that to SIGILL at the F16C convert itself — VEX
  execution is broken under WHPX on this host (README). The
  known-working form is therefore
  `cargo run -- fgo-test --guest bliss16 --accel tcg --cpu max ...`
  (see [README Usage](../README.md#usage)); expect a slow,
  software-emulated run. Snapshot tags must then encode that
  accel/cpu tuple — see [snapshots.md](snapshots.md). The `bliss`
  enriched default must never be applied here: under TCG the
  `qemu64,...` string would replace the required `max` model and
  break restore of every `bliss16-tcg-max-*` snapshot, so the
  `bliss16` profile default stays bare `qemu64` and the explicit
  `--cpu max` form is untouched.

Results per guest/bundle are deliberately not restated here; they are
recorded once, with evidence, in
[README Phase 4 results](../README.md#phase-4-results-so-far).
