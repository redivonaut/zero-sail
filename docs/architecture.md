# Architecture

Zero Sail is a Rust supervisor/launcher: `src/main.rs` parses the CLI and
builds a `QemuConfig`, and `src/supervisor.rs` locates QEMU/`adb`, spawns
QEMU, and drives the guest over QMP, a serial socket, and adb.
`src/probe.rs` only supplies the default accelerator recommendation.
Research results themselves live in the [README](../README.md) — see
[Phase 4 results](../README.md#phase-4-results-so-far); this page describes
how the code runs, not what any guest achieved.

```text
CLI (src/main.rs)
  -> probe::run().recommended_accel     (default --accel, overridable)
  -> QemuConfig { .. } + parse_config_args()
  -> supervisor::AndroidSession / run_*()
       -> spawn_qemu()        QEMU process, stdout/stderr inherited
       -> QmpClient           QMP over TCP 127.0.0.1:4444 (screendump, savevm, quit)
       -> SerialLink          guest console over TCP socket (default 7777)
       -> adb (-s 127.0.0.1:<adb-port>)   shell, install, logcat, push/pull
```

## CLI (`src/main.rs`)

With no subcommand, `probe` runs. Subcommands: `probe [--json]`,
`check-qemu`, `plan`, `smoke`, `boot-linux`, `boot-android`, `fgo-test`,
`help`. Shared flags parsed by `parse_config_args` include `--accel`,
`--memory`, `--smp`, `--cpu`, `--machine`, `--audio-device`, `--window`,
`--loadvm`, `--snapshot-after-boot`, `--snapshot-before-shutdown`.
`boot-android`/`fgo-test` additionally select a guest profile with
`--guest` and accept path/port overrides (`--kernel`, `--initrd`,
`--cdrom`, `--disk`, `--serial-log`, `--serial-port`, `--adb-port`,
`--net-device`, `--append`, `--timeout`, `--screendump` /
`--apk-dir`, `--screendump-dir`, `--rounds`).
Per-guest defaults are in [guests.md](guests.md); full command list in
[README Usage](../README.md#usage).

## Accelerators (`src/probe.rs`)

`probe::run()` reports OS/arch, CPU brand, hypervisor-present and
hardware-virtualization (CPUID, or inferred from a running hypervisor),
memory, and disks (SSDs first). The pure, unit-tested
`recommend_accel(os, arch, has_virt)` returns: `whpx` on Windows x86_64
with virt, `kvm` on Linux x86_64/aarch64 with virt, `hvf` on macOS
aarch64 (or macOS x86_64 with virt), otherwise `tcg`.
Every run subcommand defaults `accel` to this recommendation and lets
`--accel` override it — which is how the Bliss 16 TCG form is spelled
(see [guests.md](guests.md)).

## QEMU command line (`QemuConfig::build_args`)

`build_args()` assembles: `-accel`, `-m`, `-smp`, `-display none|sdl`
(`--window` flips headless off), and QMP at
`tcp:127.0.0.1:4444,server=on,wait=off` (port from `qmp_port`, default
4444). Optional pieces, keyed off `QemuConfig` fields:

- Boot: `-kernel` / `-initrd` / `-append`; `-no-reboot` where set.
- Serial: a socket chardev (`socket,id=ser0,host=127.0.0.1,port=<p>,server=on,wait=off`
  + `-serial chardev:ser0`) when `serial_socket_port` is set — this
  supersedes file serial in Android runs — else `-serial file:<path>`.
- Machine/CPU: `-M <machine>`, `-cpu <cpu>` when set.
- CD-ROM: `-drive file=<iso>,media=cdrom,if=ide,index=2,readonly=on`.
- Data disk: `-drive file=<qcow2>,if=ide,index=0,format=qcow2`.
- Network: `-netdev user,id=n0,hostfwd=tcp::<port>-10.0.2.15:5555` plus a
  NIC device (default `virtio-net-pci`). This is QEMU user-mode
  networking; the guest is statically addressed at 10.0.2.15 by the
  serial setup below (gateway 10.0.2.2, DNS 10.0.2.3 in that same code).
- Audio: `-audiodev none,id=snd0` (silent backend) plus `intel-hda` +
  `hda-duplex`, or `AC97`, or a named `--audio-device` value.
- `-loadvm <tag>` when restoring a snapshot; the two snapshot-*capture*
  hooks are supervisor-side and emit no QEMU argument (unit-tested).

`locate_qemu()` tries `$ZERO_SAIL_QEMU`, legacy `$FGO_EMU_QEMU`, then
PATH, then common install dirs; `locate_adb()` similarly tries
`$ZERO_SAIL_ADB`, legacy `$FGO_EMU_ADB`, then PATH (and the WinGet
Platform-Tools install on Windows). See
[development.md](development.md#environment-variables).

## Driving the guest

Three channels, all in `supervisor.rs`:

- **QMP** (`QmpClient`): greeting, `qmp_capabilities`, then commands —
  `query-status`/`query-version` (smoke), `screendump` (PNG, PPM
  fallback), `human-monitor-command` with `savevm <tag>`,
  `system_powerdown`, `quit`. Shutdown is tried in that order:
  powerdown, QMP quit, kill.
- **Serial socket** (`SerialLink`, Android runs default port 7777):
  bidirectional. Output is mirrored to the serial log file and scanned
  for the `console:/ #` prompt; on prompt (and every 60 s after, unless
  suppressed) the harness types `SERIAL_DIAG_COMMANDS` into the guest
  root shell: rename the NIC to `eth0`, add static 10.0.2.15/24 plus
  routes in Android's netd tables, set DNS, enable the native bridge,
  and start adbd on TCP 5555 (`service.adb.tcp.port` + restart).
  This path only exists where the guest presents a console shell —
  README notes serial-root diagnostics exist only on Android-x86 9
  (see [troubleshooting.md](troubleshooting.md#diagnostic-tooling-pointers)).
- **adb**: `AndroidSession` wraps every call as `adb -s 127.0.0.1:<port>`
  (shell, push/pull, install-multiple, logcat, screendump-adjacent
  `input` taps). Child commands run through `run_with_timeout`, which
  captures output via temp files so a chatty child cannot deadlock on a
  full pipe.

## Data flow: `boot-android`

1. `guest_profile()` picks kernel/initrd/ISO/data-disk paths (guests.md).
2. `AndroidSession::spawn` validates kernel/initrd/CD-ROM exist, creates
   the 16G qcow2 data disk if absent (`ensure_qcow2` via `qemu-img`),
   and — for `--loadvm` — fails fast unless `qemu-img snapshot -l` lists
   the tag on that disk.
3. If the kernel append contains `DATA=` and the disk has no ext
   superblock where the formatter puts it, the one-shot formatter runs
   (below); an already-formatted disk is reused untouched.
4. QEMU spawns; serial link connects; the session polls
   `adb shell getprop sys.boot_completed` (first attempt ~15 s, then
   every 10 s) while pumping serial, until `=1`, QEMU exit, or timeout.
5. On success: optional `--snapshot-after-boot` (after a 20 s settle),
   a QMP screendump (default `images/android-boot.png`), a `/data`
   mount check, optional `--snapshot-before-shutdown`, then shutdown.
   PASS is exactly `sys.boot_completed=1` (Rank S in README terms).

## Data flow: `fgo-test`

Same spawn/boot spine, then: keyguard dismiss (including a swipe-up —
see [troubleshooting.md](troubleshooting.md)), a best-effort `adb root`
+ reconnect, the optional after-boot snapshot point (before install),
`push_houdini_if_present`, guest-audio checks, then
`adb install-multiple -r <splits>` (one reconnect-and-retry), a
native-bridge readiness poll, immersive-mode pre-seeding, a `monkey`
launch, timed screendumps (6/12/20/45 s), an smaps capture, then taps
driving toward later screens and `late_rounds` observation rounds
(taps alternate centre / data-update START position so late dialogs
still get tapped on slow guests). At the end it captures logcat and a
tombstone if present, classifies from foreground activity + logcat
signatures (not launched / blocked-at-init / blocked-at-render /
launched), optionally takes the before-shutdown snapshot, and shuts
down. On Android-x86 only, the serial-gated diagnostics (PC sampler,
stall snapshot, network strace) also run between launch and driving.
Full evidence and outcomes: [README Phase 4](../README.md#phase-4-results-so-far).

## Persistent `DATA=` disk and the formatter

Android guests boot with `DATA=/dev/sda1` on the kernel append line
(guests.md). The guest initrd mounts that device verbatim and never
formats it, so a blank disk must arrive partitioned and ext4-formatted.
Detection is conservative: `disk_needs_format` reads sector 2050 (the
superblock sector for the partition the formatter writes at sector
2048) via `qemu-img dd` and checks the ext magic `0xEF53`; a read
failure is treated as "already formatted" — never wipe on a guess.

Formatting is a one-shot Alpine guest (`format_data_disk`): the same
tiny Linux kernel/initramfs as `boot-linux`
(`images/vmlinuz-virt`, `images/initramfs-busybox.cpio.gz`, prepared
by `scripts/prepare-linux-smoke.py`), booted with the data disk
attached and `zero-sail-format-data` on its cmdline. Its `/init`
hand-writes a single-partition MBR, then — on a later boot, once the
running kernel can see `/dev/sda1` — runs `mke2fs` ext4 and prints the
`ZERO-SAIL-DATA-FORMATTED` sentinel; `images/format-data.log` captures
the serial output. Up to three boots are attempted because the first
boot powers off after the MBR write.

## Snapshots

Internal qcow2 `savevm` snapshots on the data disk, captured via the
HMP-over-QMP path and restored with `-loadvm`. Mechanics, the
tag-tuple rule, and the measured numbers are in
[snapshots.md](snapshots.md).

## Where outputs land

Everything generated lives under `images/` (gitignored — see
[development.md](development.md#images-policy)). Typical contents:
guest kernels/initrds/ISOs and the per-guest `*-data.qcow2` disks,
`images/houdini9_y.sfs`, `images/android-boot.log`,
`images/android-boot.png`, `images/linux-boot.log`,
`images/format-data.log`, the user-supplied splits under
`images/fgo/`, and `fgo-test` evidence under `images/fgo-test/`
(screendump PNGs, `fgo-logcat.txt`, `fgo-smaps-<label>.txt` /
`fgo-maps-<label>.txt`, `fgo-pc.txt`, `fgo-stall-snapshot*.txt`,
`fgo-strace.txt`, `tombstone_00.txt`).
