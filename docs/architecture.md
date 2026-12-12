# Architecture

Zero Sail is a Rust supervisor/launcher: `src/main.rs` parses the CLI and
builds a `QemuConfig`, and `src/supervisor.rs` locates QEMU/`adb`, spawns
QEMU, and drives the guest over QMP, a serial socket, and adb.
In the run path, `src/probe.rs` supplies the default accelerator
recommendation; separately, `probe` is its own subcommand reporting
OS/arch, CPU, memory and disks.
Research results themselves live in the [README](../README.md) — see
[Phase 4 results](../README.md#phase-4-results-so-far); this page describes
how the code runs, not what any guest achieved.

```text
CLI (src/main.rs)
  -> probe::recommended_accel_only()   (default --accel, overridable)
  -> QemuConfig { .. } + parse_config_args()
  -> supervisor::AndroidSession / run_*()
       -> spawn_qemu()        QEMU process (stdio inherited, or piped+forwarded on Windows)
       -> QmpClient           QMP over TCP 127.0.0.1:4444 (screendump, savevm, quit)
       -> SerialLink          guest console over TCP socket (default 7777)
       -> adb (-s 127.0.0.1:<adb-port>)   shell, install, logcat, push/pull
```

## CLI (`src/main.rs`)

With no subcommand, `probe` runs. Subcommands: `probe [--json]`,
`check-qemu`, `plan`, `smoke`, `boot-linux`, `boot-android`, `fgo-test`,
`setup`, `checkpoint`, `help`. Shared flags parsed by
`parse_config_args` include `--accel`, `--memory`, `--smp`, `--cpu`,
`--machine`, `--audio-device`, `--window`, `--loadvm`,
`--snapshot-after-boot`, `--snapshot-before-shutdown`, `--usb-tablet`
(experimental touch path; windowed only — see below), and
`--ram-guard-gb` (strict host-RAM guard; see the RAM guard note under
[Data flow: `boot-android`](#data-flow-boot-android)).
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

`build_args()` assembles: `-accel`, `-m`, `-smp`, the display shape, and
QMP at `tcp:127.0.0.1:4444,server=on,wait=off` (port from `qmp_port`,
default 4444). The display is `-display sdl` with `--window`, otherwise
`-display none` — or `-display egl-headless,gl=on` when headless and a
GL-capable `--vga-device` is set (a GL device cannot realize under
`-display none`); headless GL also starts `-vnc 127.0.0.1:<qmp+1>`
(`--vnc-port`, `0` disables) for screendumps. Optional pieces, keyed off
`QemuConfig` fields:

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
- Experimental touch path: `-device qemu-xhci` + `-device usb-tablet`
  when `usb_tablet` is set (`--usb-tablet`) and the display is
  windowed — headless runs ignore the flag. Bliss maps the tablet to
  `touch.deviceType = touchScreen` (shipped `.idc`) so guest clicks
  arrive as TouchEvents; default off, experimental (caveats: README
  Status/Phase 3, [user-guide](user-guide.md#driving-the-window-by-hand)).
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
2. A host RAM guard check (`ram_guard_check`) runs before any side
   effect — every spawning path (`smoke`, `boot-linux`, `boot-android`,
   `fgo-test`) does this; `plan` never spawns, so it never refuses.
   Warn-only by default (guest + 4 GiB margin); `--ram-guard-gb N`
   makes it strict (a refusal creates no disk and spawns no QEMU). On
   Windows the verdict runs on commit headroom (`GlobalMemoryStatusEx`
   `ullAvailPageFile` — the pool QEMU's `-m` draws from, and the
   ceiling `cannot set up guest memory 'pc.ram'` hits); physical-RAM
   pressure alone is an advisory NOTE (guest RAM will be
   pagefile-backed — paging slowdown, spawn still fine).
3. `AndroidSession::spawn` validates kernel/initrd/CD-ROM exist, creates
   the 16G qcow2 data disk if absent (`ensure_qcow2` via `qemu-img`),
   and — for `--loadvm` — fails fast unless `qemu-img snapshot -l` lists
   the tag on that disk.
4. If the kernel append contains `DATA=` and the disk has no ext
   superblock where the formatter puts it, the one-shot formatter runs
   (below); an already-formatted disk is reused untouched.
5. QEMU spawns; serial link connects; the session polls
   `adb shell getprop sys.boot_completed` (first attempt at +5 s, then
   every 5 s until adbd answers, then every 2 s) while pumping serial,
   until `=1`, QEMU exit, or timeout.
6. On success: optional `--snapshot-after-boot` (after a 20 s settle),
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
`--hold-open` parks the session instead of shutting down (stop via a
`STOP` file, stdin `quit`, or QMP), a game-presence tracker ends the
drive/late phases early if the game main pid disappears, and
`--no-drive-taps` / `--setprop` / `--launch-unity-extra` alter driving
and launch as documented in the CLI help.
Full evidence and outcomes: [README Phase 4](../README.md#phase-4-results-so-far).

```mermaid
flowchart TD
    A["CLI subcommand: boot-android or fgo-test"] --> B["main builds QemuConfig<br/>accel from the probe recommendation unless --accel overrides it"]
    B --> C["AndroidSession::spawn<br/>validate kernel, initrd and CD-ROM exist<br/>ensure the 16G qcow2 data disk exists"]
    C --> D{"Loadvm tag configured?"}
    D -- "yes" --> E["Fail fast unless qemu-img snapshot -l<br/>lists the tag on the data disk"]
    D -- "no" --> F["Data-disk format check"]
    E --> F
    F --> G{"DATA= append and disk_needs_format?"}
    G -- "yes" --> H["format_data_disk boots the Alpine formatter<br/>ext superblock checked at sector 2050"]
    G -- "no" --> I["Reuse the disk without formatting<br/>already formatted, no DATA= append, or a read failure"]
    H --> J["spawn_qemu with QemuConfig::build_args<br/>-accel, -m and -smp, plus -cpu and -M when set<br/>-drive with format=qcow2, -loadvm only when set"]
    I --> J
    J --> K["AndroidSession::wait_boot_completed<br/>pump serial and poll adb getprop sys.boot_completed<br/>first attempt at +5 s, 5 s cadence until adbd answers, then 2 s"]
    K --> L{"Root serial prompt seen?"}
    L -- "yes, Android-x86 only" --> M["Type the SERIAL_DIAG_COMMANDS batch<br/>rename the NIC to eth0, static 10.0.2.15, DNS, adbd on TCP 5555"]
    L -- "no" --> N["Skip the serial diag batch"]
    M --> O{"Boot completed equals 1?"}
    N --> O
    O -- "no" --> P["Capture screendump evidence where the run path provides it<br/>Shutdown ladder: grace, system_powerdown, QMP quit, kill"]
    O -- "yes" --> Q{"Subcommand?"}
    Q -- "boot-android" --> R["Optional snapshot-after-boot after the 20 s settle<br/>QMP screendump and /data mount check"]
    R --> R2["Optional snapshot-before-shutdown savevm"]
    R2 --> S1["Shutdown ladder<br/>system_powerdown, then QMP quit, then kill"]
    S1 --> T1["boot-android PASS only when boot_completed is 1"]
    Q -- "fgo-test" --> U["Dismiss keyguard including a swipe-up<br/>best-effort adb root, then reconnect"]
    U --> V["Optional snapshot-after-boot<br/>after boot and adb root, before install"]
    V --> W{"Skip-install set?"}
    W -- "no" --> X["push_houdini_if_present and guest-audio checks<br/>adb install-multiple -r with one reconnect retry<br/>pm path verify, native-bridge poll, logcat clear, immersive seed"]
    X --> Y["Unlock keyguard again, then launch via monkey"]
    W -- "yes, resume restored snapshot" --> Z["Skip install, Houdini push, after-boot snapshot and monkey launch<br/>restored logcat is preserved to a file then cleared<br/>pm path still verifies the package is present<br/>shepherd the restored running app instead"]
    Y --> AA["Timed screendumps and smaps capture<br/>serial-gated diagnostics on Android-x86 only"]
    Z --> AA
    AA --> AB["Drive taps, then late observation rounds<br/>screendumps and smaps during driving and late rounds"]
    AB --> AC["Capture logcat and a tombstone if present<br/>classify from foreground activity and logcat signatures"]
    AC --> AD["Optional snapshot-before-shutdown savevm"]
    AD --> S2["Shutdown ladder<br/>system_powerdown, then QMP quit, then kill"]
```

The flow above follows `AndroidSession::spawn` and `wait_boot_completed` in
`supervisor.rs`: serial diagnostics run only when the guest root prompt
appears, and the `fgo-test` branch alone drives taps and late rounds after launch.

## First-run UX and checkpoints (`src/launcher.rs`)

`setup` (prerequisite checks, guest-prep offer, FGO splits check, next
command) and `checkpoint save|list|restore|delete` live in `launcher.rs`,
dispatched from `main.rs`. Checkpoints are host-side copies of the
profile data disk under `images/checkpoints/` with a sha256 record and a
metadata text file — disk files, not internal snapshots (`savevm` is
blocked on the WHPX path). `list` re-verifies, `restore` keeps a `.bak`
of the current disk and re-checks. See [packaging.md](packaging.md) and
[user-guide.md](user-guide.md).

## Screendumps under headless GL (`src/vnc_client.rs`)

When a GL scanout has no QMP surface (`no surface`), the supervisor
captures through the loopback VNC/RFB listener it started with
`-vnc 127.0.0.1:<qmp+1>`; `vnc_client.rs` is the RFB 3.8 client that
requests a raw framebuffer update. `--vnc-port` forces the port and `0`
disables it; the QMP screendump remains the fallback path.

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
tag-tuple naming convention, and the measured numbers are in
[snapshots.md](snapshots.md).

```mermaid
flowchart TD
    A["Capture run: cold boot<br/>encode accel, cpu, smp, memory and machine in the tag<br/>(naming convention; the harness checks only that the tag exists)"] --> B["sys.boot_completed equals 1<br/>with the 20 s settle before capture"]
    B --> C{"Snapshot-after-boot set?"}
    C -- "yes" --> D["savevm the tag via HMP over QMP<br/>RAM, device and disk state on the data qcow2"]
    C -- "no" --> E["Continue without an after-boot snapshot"]
    D --> F["Live guest continues<br/>disk writes after capture: installs and downloads"]
    E --> F
    F --> G{"Snapshot-before-shutdown set?"}
    G -- "yes" --> H["savevm the tag just before shutdown<br/>end-of-run checkpoint with no settle wait"]
    G -- "no" --> I["Shutdown ladder"]
    H --> I
    I --> J["Later restore run<br/>same accel, cpu, smp, memory and machine tuple required<br/>(a QEMU requirement; the harness does not check it)"]
    J --> K{"Tag listed by qemu-img snapshot -l?"}
    K -- "no" --> L["Fail fast in AndroidSession::spawn<br/>before any QEMU spawn"]
    K -- "yes" --> M["QEMU -loadvm restores the tag<br/>RAM and disk revert to the snapshot point"]
    M --> N["Work after the snapshot point is discarded<br/>an after-boot restore saves boot time, not game progress"]
    N --> O{"Skip-install resume of a mid-download checkpoint?"}
    O -- "yes" --> P["Skip install, Houdini push and wait, logcat clear and monkey launch<br/>pm path still verifies the package<br/>drive and late phases shepherd the restored app"]
    O -- "no" --> Q["Proceed with the normal run path<br/>for example reinstall after an after-boot restore"]
```

This lifecycle is the supervisor-side view from `save_snapshot` and the
`--loadvm` spawn check in `supervisor.rs`; see [snapshots.md](snapshots.md)
for capture mechanics, tag discipline, and measured restore numbers.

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
`fgo-strace.txt`, `tombstone_00.txt`), plus disk-file checkpoints under
`images/checkpoints/` (`<name>.qcow2` + `.sha256` + `.txt` metadata,
written by `checkpoint save`).
