//! QEMU supervisor: locate QEMU, build its command line, spawn it, and
//! drive it over QMP. The `smoke` subcommand proves QEMU itself starts;
//! `boot-linux` (Phase 2a) proves guest code actually executes by booting
//! a tiny kernel+initramfs and checking its serial log for a sentinel;
//! `boot-android` (Phase 2b) boots an Android-x86 live image via direct
//! kernel boot and verifies it through adb + a QMP screendump.
//!
//! Flow per run: `main` fills a `QemuConfig`; a `run_*` entry point
//! locates QEMU, spawns it, then drives it via QMP and/or adb/serial
//! until a pass criterion or timeout, always shutting QEMU down and
//! returning a joined step summary (evidence included on error).
//! Android runs go through `AndroidSession`: spawn (validate inputs,
//! ensure the data disk, maybe format it, maybe check a `-loadvm` tag),
//! wait for `sys.boot_completed`, then drive/classify (taps, screendumps,
//! logcat) in `run_fgo_test`, then snapshot hooks and shutdown.
//!
//! Transports: QMP over localhost TCP (see `QmpClient` for the protocol
//! assumptions); a bidirectional serial socket when configured —
//! Android-x86 drops to a root shell on ttyS0 (`console:/ #`) reachable
//! this way, which is how adbd-on-TCP and the eth0 rename are
//! bootstrapped; guests without that shell (Bliss) never trigger the
//! serial diag batch, so serial-root steps are skipped. adb reaches the
//! guest over user-net hostfwd to port 5555.
//!
//! A blank DATA disk is partitioned+ext4-formatted by a one-shot Alpine
//! formatter guest before first Android boot (see `format_data_disk`).
//! Internal snapshots (`savevm`/`-loadvm`) capture RAM+device+disk:
//! restore requires the capture run's accel/cpu/smp/memory/machine
//! tuple and reverts the disk to the snapshot point (see the
//! `QemuConfig` snapshot fields). Binary lookup falls back through env
//! vars (`ZERO_SAIL_QEMU`/`ZERO_SAIL_ADB`, with legacy `FGO_EMU_*`
//! spellings), PATH, and well-known install dirs (see `locate_qemu` /
//! `locate_adb`).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

/// Everything needed to build one QEMU command line (see `build_args`):
/// accelerator/memory shape, direct-boot media, serial transport,
/// networking/audio devices, and snapshot hooks. `None`/`false` fields
/// simply omit their QEMU flags. Defaults in `impl Default` are the
/// `smoke` shape (WHPX, 6 GiB, 4 vCPUs, headless, QMP on 4444).
#[derive(Debug, Clone)]
pub struct QemuConfig {
    /// QEMU accelerator (`-accel`), e.g. "whpx" / "kvm" / "hvf" / "tcg";
    /// normally seeded from the probe recommendation in `main`.
    pub accel: String,
    /// Guest RAM in MiB (`-m`).
    pub memory_mb: u32,
    /// Guest vCPU count (`-smp`).
    pub smp: u32,
    /// Localhost TCP port for the QMP server
    /// (`-qmp tcp:127.0.0.1:<port>,server=on,wait=off`).
    pub qmp_port: u16,
    /// True: `-display none` (except a GL `vga_device`, which needs
    /// `-display egl-headless,gl=on` — see `vga_device`).
    /// False: `-display sdl` (interactive window).
    pub headless: bool,
    /// Deprecated SDL pointer-capture hint (windowed display only):
    /// accepted for CLI compatibility but now a no-op — both values
    /// emit the plain `-display sdl` shape. The seamless-cursor
    /// modes this flag used to select are both broken in QEMU
    /// 11.1/11.2 Windows builds: the absolute `usb-tablet`
    /// soft-grab drops mouse BUTTON events for absolute devices
    /// (live-proven 2026-12-12 on Bliss 15: motion reached the
    /// guest tablet, zero button events across clicks and a held
    /// drag — the SDL #5301 family plus ui/sdl2.c's static
    /// button-state latch swallow later clicks), and
    /// `show-cursor=on` + click-to-grab kills button delivery too
    /// (same live test: with show-cursor, BTN_MOUSE never reached
    /// the guest; without it, click 1 grabs and click 2+ arrive as
    /// taps). The shipped shape is QEMU's standard relative PS/2
    /// mouse UX: the first click inside the window grabs the
    /// pointer, Ctrl+Alt+G releases it, and Android classifies the
    /// mouse as a mouse (click = tap).
    pub sdl_grab: bool,
    /// Experimental touch-input path (windowed only): adds
    /// `-device qemu-xhci -device usb-tablet`. The tablet is an
    /// absolute-pointer device Bliss maps to
    /// `touch.deviceType = touchScreen` (shipped
    /// `QEMU_QEMU_USB_Tablet.idc`), so guest clicks arrive as real
    /// TouchEvents - which FGO's battle UI requires (it ignores
    /// mouse-source input; live-proven 2026-12-12: a delivered
    /// BTN_MOUSE click on a dialog button did nothing while an adb
    /// touch tap at the same coordinates worked). Default off: the
    /// seamless-cursor-era usb-tablet diagnostics dropped button
    /// events in that shape; this flag exists to test the classic
    /// `-display sdl` + tablet combination.
    pub usb_tablet: bool,
    /// VGA/display device model (e.g. "virtio-vga-gl" for VirGL).
    /// None (default) emits no `-vga` arg at all, leaving QEMU's
    /// default std VGA in place (byte-identical to the historical
    /// command line). Some(dev) emits `-vga none` plus
    /// `-device <dev>` to suppress that default and attach the
    /// requested device instead. When `dev` contains "gl", the
    /// display becomes GL-capable automatically (no extra flag):
    /// windowed `-display sdl,gl=on` (same shape under `--no-grab`
    /// — see `sdl_grab`), or headless `-display egl-headless,gl=on`.
    /// The headless GL shape is
    /// required, not cosmetic: under `-display none` a
    /// virtio-gpu-gl/vga-gl device fails QEMU realize ("The
    /// display backend does not have OpenGL support enabled"),
    /// while egl-headless renders guest GL to the host GPU and
    /// blits each scanout back into the console pixman surface
    /// (`egl_fb_read` in QEMU's `egl_scanout_flush`). No
    /// `rendernode=` is ever emitted (ignored on Windows, where
    /// EGL goes through ANGLE/D3D11). Headless with a non-GL
    /// device (or none) stays `-display none`.
    /// NOTE: QMP screendump under headless GL is NOT usable once
    /// the guest performs a VirGL `SET_SCANOUT` (scanout kind
    /// `SCANOUT_TEXTURE` -> `"no surface"`; see `vnc_port`), and
    /// may be black under windowed `sdl,gl=on` (SDL-GL never
    /// writes the pixman surface) — keep the in-guest
    /// `adb exec-out screencap -p` fallback for windowed runs.
    pub vga_device: Option<String>,
    /// VNC screendump listener (`-vnc 127.0.0.1:<port>`, loopback,
    /// no password): emitted automatically alongside
    /// `-display egl-headless,gl=on` so `AndroidSession::screendump`
    /// can capture frames over RFB when QMP screendump hits the
    /// `SCANOUT_TEXTURE` gate above (egl-headless blits each guest
    /// flush into the console pixman surface and notifies 2D
    /// listeners such as VNC). `None` (default) = automatic port
    /// (`qmp_port + 1`, skipping this config's own adb/serial/QMP
    /// ports; see `QemuConfig::vnc_screendump_port`); `Some(0)`
    /// disables the listener (and the VNC capture path);
    /// `Some(p)` forces port `p`. Only ever emitted in the
    /// headless-GL shape — windowed SDL-GL never fills the pixman
    /// surface a VNC client would read. Supervisor-side capture
    /// only: no guest input is ever sent over this connection.
    pub vnc_port: Option<u16>,
    /// Direct kernel boot (Phase 2a): -kernel/-initrd/-append. None = no guest.
    pub kernel: Option<PathBuf>,
    pub initrd: Option<PathBuf>,
    pub append: Option<String>,
    /// Guest serial port captured to this file (-serial file:<path>).
    /// Superseded by serial_socket_port when both are set.
    pub serial_log: Option<PathBuf>,
    /// If set, expose the serial port on a TCP socket instead of a file
    /// (bidirectional: the harness can read a guest shell and send commands).
    pub serial_socket_port: Option<u16>,
    /// -no-reboot: a guest reboot (e.g. panic=-1) exits QEMU instead of
    /// rebooting. Poweroff exits regardless.
    pub no_reboot: bool,
    /// -cpu / -M machine type; None leaves QEMU defaults.
    pub cpu: Option<String>,
    pub machine: Option<String>,
    /// ISO attached as IDE CD-ROM (Android-x86 Live CD: initramfs finds
    /// system.sfs on it).
    pub cdrom: Option<PathBuf>,
    /// IDE hard disk (qcow2). Created as 16G by `AndroidSession::spawn`
    /// (used by both `run_android_boot` and `run_fgo_test`) if missing.
    pub disk: Option<PathBuf>,
    /// If set, user-mode networking with hostfwd tcp::<port>-:5555 so the
    /// host can `adb connect 127.0.0.1:<port>`.
    pub adb_hostfwd_port: Option<u16>,
    /// NIC device model for the user netdev (default virtio-net-pci).
    pub net_device: Option<String>,
    /// Sound device model: "intel-hda" (controller + hda-duplex codec),
    /// "ac97", or any other QEMU audio device name. None = no sound device.
    /// Android guests with no audio output leave
    /// AudioManager.PROPERTY_OUTPUT_SAMPLE_RATE null, which crashes apps
    /// that parse it (observed: FGO/CRIWARE); a silent-backend device
    /// gives the guest HAL an output to enumerate.
    pub audio_device: Option<String>,
    /// Internal qcow2 VM snapshot to restore at startup (-loadvm <tag>):
    /// restores RAM+device+disk state captured by save_snapshot. The
    /// accel/cpu/smp/memory/machine tuple must match the capture run.
    pub loadvm: Option<String>,
    /// If set, capture an internal VM snapshot under this tag once the
    /// guest has booted and settled (see AndroidSession::save_snapshot).
    /// NOTE: restoring reverts the disk too — work done after the
    /// snapshot point (installs, downloads) is discarded on restore.
    pub snapshot_after_boot: Option<String>,
    /// If set, capture an internal VM snapshot under this tag just before
    /// shutdown (end-of-run checkpoint; see
    /// AndroidSession::maybe_save_snapshot_before_shutdown). No settle
    /// wait. NOTE: restoring this tag reverts the disk to the checkpoint
    /// (e.g. post-download state); accel/cpu/smp/memory/machine must
    /// match capture.
    pub snapshot_before_shutdown: Option<String>,
    /// `fgo-test` only: resume a snapshot-restored session without
    /// reinstalling or relaunching. FGO must already be installed (and,
    /// for a mid-download checkpoint, still running) in the restored
    /// snapshot. Skips `install-multiple` (which would kill the running
    /// game process), the nativebridge-ready wait, the logcat clear, and
    /// the monkey launch; the drive/late phases then shepherd the
    /// restored process. The restored session's logcat is first preserved
    /// to `fgo-logcat-restored.txt`, then the guest buffers are enlarged
    /// and cleared so end-of-run classification scans only the resumed
    /// epoch. Supervisor-side only: never emits a QEMU arg.
    pub skip_install: bool,
    /// `fgo-test` only: the operator asserts this guest's persistent
    /// DATA disk already has the FGO splits installed (e.g. a prior
    /// run on the same disk), so skip `adb install-multiple` and go
    /// straight to the `pm path` + package-version verification below.
    /// Unlike `skip_install` (snapshot resume), everything else still
    /// runs: the Houdini push, the nativebridge-ready wait, the logcat
    /// enlarge+clear, and the monkey launch — the game is relaunched
    /// fresh on a cold-booted (or restored) guest. Default off; using
    /// it against a disk whose installed splits are stale/absent fails
    /// the `pm path` verification instead of silently installing.
    /// Supervisor-side only: never emits a QEMU arg.
    pub no_reinstall: bool,
    /// `fgo-test` only: `KEY=VALUE` Android properties (`--setprop`,
    /// repeatable), applied in one batched `adb shell setprop` call
    /// after the bridge wait, immediately before launch.
    /// Supervisor-side only: never emits a QEMU arg. Timing: issued
    /// after boot, these can only affect late-bound readers — code
    /// that reads the prop at/after launch (app startup, a zygote
    /// fork for a new process, a service polling `getprop`) — not
    /// early-boot readers that already consumed it during
    /// init/zygote/system_server startup (e.g. `ro.*` build props,
    /// `persist.sys.nativebridge`, the CPU abilist), which would
    /// need a reboot/kernel-cmdline change instead. Empty by default.
    pub setprops: Vec<String>,
    /// `fgo-test` only: `--launch-unity-extra ARGS` replaces the
    /// monkey launch with
    /// `am start -n com.aniplex.fategrandorder/jp.delightworks.Fgo.player.AndroidPlugin -e unity "ARGS"`.
    /// Ignored (with a step note) under `skip_install`: resume never
    /// relaunches. Supervisor-side only: never emits a QEMU arg.
    pub launch_unity_extra: Option<String>,
    /// Host-RAM guardrail margin in GiB (`--ram-guard-gb N`): when set,
    /// spawn is REFUSED if host available RAM < guest `memory_mb` + N GiB.
    /// None (default) is warn-only: spawn proceeds but a WARNING step is
    /// logged when available RAM < guest + `DEFAULT_RAM_GUARD_MARGIN_MB`
    /// (4 GiB). Supervisor-side only: never emits a QEMU arg. The guard
    /// reads sysinfo `available_memory` at spawn time (see
    /// `ram_guard_check`); `--ram-guard-gb 0` refuses only when available
    /// RAM cannot cover the guest itself.
    pub ram_guard_gb: Option<u64>,
    /// `fgo-test` only: `--no-drive-taps` (hands-off/user-drive): skip
    /// every post-launch supervisor tap (toast/drive/late) plus the serial
    /// pc-dump/stall/strace diagnostics; 45 s capture, presence/foreground
    /// polls, and final classification still run. Supervisor-side only.
    pub no_drive_taps: bool,
    /// `fgo-test` only: `--hold-open`: after pre-park classification
    /// evidence, park instead of shutting QEMU down until a `STOP` file
    /// in the screendump dir or a stdin `quit` line (see `park_hold_open`),
    /// then graceful shutdown + verdict. Supervisor-side only.
    pub hold_open: bool,
    /// Mouse-bridge auto-spawn (`scripts/mouse-bridge.ps1`, guest touch
    /// gestures). `None` (default) = auto: spawn for windowed runs
    /// (`!headless`), skip headless. `Some(true)` (`--bridge`) forces the
    /// spawn even headless; `Some(false)` (`--no-bridge`) never spawns.
    /// The bridge child is killed by `AndroidSession::shutdown` and
    /// re-spawned on the next launch. Supervisor-side only; never emits
    /// a QEMU arg.
    pub bridge: Option<bool>,
}

impl Default for QemuConfig {
    fn default() -> Self {
        Self {
            accel: "whpx".to_string(),
            memory_mb: 6144,
            smp: 4,
            qmp_port: 4444,
            headless: true,
            sdl_grab: true,
            usb_tablet: false,
            vga_device: None,
            vnc_port: None,
            kernel: None,
            initrd: None,
            append: None,
            serial_log: None,
            serial_socket_port: None,
            no_reboot: false,
            cpu: None,
            machine: None,
            cdrom: None,
            disk: None,
            adb_hostfwd_port: None,
            net_device: None,
            audio_device: None,
            loadvm: None,
            snapshot_after_boot: None,
            snapshot_before_shutdown: None,
            skip_install: false,
            no_reinstall: false,
            setprops: Vec::new(),
            launch_unity_extra: None,
            ram_guard_gb: None,
            no_drive_taps: false,
            hold_open: false,
            bridge: None,
        }
    }
}

impl QemuConfig {
    /// `-display` argument value for this config (single source of
    /// truth for `build_args` and the launching step logs): a
    /// GL-capable VGA device (e.g. virtio-vga-gl/VirGL) makes the
    /// display GL-capable automatically — windowed
    /// `sdl,gl=on`, headless `egl-headless,gl=on` — while the
    /// default (no vga_device) and non-GL headless shapes stay
    /// `none`/`sdl`. `--no-grab` only affects the windowed SDL
    /// shape: egl-headless has no grab/cursor concepts.
    /// True iff this config takes the `-display egl-headless,gl=on`
    /// shape: headless with a GL-capable `vga_device`. Single
    /// predicate shared by `display_arg` and `vnc_screendump_port`
    /// so the automatic VNC listener can never drift from the
    /// automatic egl-headless selection.
    fn headless_gl(&self) -> bool {
        self.headless
            && self
                .vga_device
                .as_deref()
                .map_or(false, |dev| dev.contains("gl"))
    }

    /// Loopback VNC port for supervisor screendumps, if this config
    /// should run a VNC listener (see the `vnc_port` field docs).
    /// Automatic allocation is `qmp_port + 1` (default 4445, clear
    /// of the default QMP 4444 / adb 5555 / serial 7777 shape and
    /// scaling with the per-guest `--qmp-port` convention), bumped
    /// past any of this config's own QMP/adb/serial ports on
    /// collision. A deliberate non-5900 base: 5900 is the
    /// conventional display-0 VNC port a user's own VNC server
    /// would already hold. `None` when not headless-GL, when
    /// disabled via `Some(0)`, or when `qmp_port` is 65535 (no
    /// neighbour port to bump to within range).
    fn vnc_screendump_port(&self) -> Option<u16> {
        if !self.headless_gl() {
            return None;
        }
        match self.vnc_port {
            Some(0) => None,
            Some(p) => Some(p),
            None => {
                let taken = [
                    self.qmp_port,
                    self.adb_hostfwd_port.unwrap_or(0),
                    self.serial_socket_port.unwrap_or(0),
                ];
                let mut cand = self.qmp_port.checked_add(1)?;
                while taken.contains(&cand) {
                    cand = cand.checked_add(1)?;
                }
                Some(cand)
            }
        }
    }

    fn display_arg(&self) -> String {
        let gl_display = self
            .vga_device
            .as_deref()
            .map_or(false, |dev| dev.contains("gl"));
        if self.headless_gl() {
            // QEMU 11.1 egl-headless defaults GL on
            // (early_egl_headless_init uses DISPLAY_GL_MODE_ON
            // unless gl= is given) and sets display_opengl,
            // satisfying virtio-gpu-gl realize without a window;
            // gl=on is spelled out for parity with sdl,gl=on.
            // Never add rendernode= on Windows: egl_init ignores
            // it there (EGL_DEFAULT_DISPLAY via ANGLE D3D11).
            "egl-headless,gl=on".to_string()
        } else if self.headless {
            "none".to_string()
        } else if gl_display {
            // `--no-grab` (sdl_grab=false) emits the same shape:
            // show-cursor=on + click-to-grab drops mouse button
            // events in QEMU 11.1/11.2 Windows builds (live-proven
            // 2026-12-12); the standard relative-mouse shape is the
            // one whose clicks reliably reach the guest.
            "sdl,gl=on".to_string()
        } else {
            "sdl".to_string()
        }
    }

    /// Command-line arguments (excluding the binary itself).
    pub fn build_args(&self) -> Vec<String> {
        let mut args = vec![
            "-accel".to_string(),
            self.accel.clone(),
            "-m".to_string(),
            self.memory_mb.to_string(),
            "-smp".to_string(),
            self.smp.to_string(),
            "-display".to_string(),
            self.display_arg(),
            // QMP (QEMU Monitor Protocol) over localhost TCP — used
            // later for screendumps, status queries, and shutdown.
            // server=on,wait=off is the modern spelling of server,nowait.
            "-qmp".to_string(),
            format!("tcp:127.0.0.1:{},server=on,wait=off", self.qmp_port),
        ];
        if let Some(port) = self.vnc_screendump_port() {
            // Passwordless loopback VNC alongside egl-headless: the
            // supervisor's RFB screenshot client (src/vnc_client.rs)
            // reads the shadow pixman surface egl-headless blits
            // into, bypassing QMP screendump's SCANOUT_TEXTURE gate.
            args.push("-vnc".to_string());
            args.push(format!("127.0.0.1:{port}"));
        }
        if self.no_reboot {
            args.push("-no-reboot".to_string());
        }
        if let Some(kernel) = &self.kernel {
            args.push("-kernel".to_string());
            args.push(kernel.to_string_lossy().into_owned());
        }
        if let Some(initrd) = &self.initrd {
            args.push("-initrd".to_string());
            args.push(initrd.to_string_lossy().into_owned());
        }
        if let Some(append) = &self.append {
            args.push("-append".to_string());
            args.push(append.clone());
        }
        if let Some(tag) = &self.loadvm {
            args.push("-loadvm".to_string());
            args.push(tag.clone());
        }
        if let Some(port) = self.serial_socket_port {
            args.push("-chardev".to_string());
            args.push(format!(
                "socket,id=ser0,host=127.0.0.1,port={port},server=on,wait=off"
            ));
            args.push("-serial".to_string());
            args.push("chardev:ser0".to_string());
        } else if let Some(log) = &self.serial_log {
            args.push("-serial".to_string());
            args.push(format!("file:{}", log.display()));
        }
        if let Some(machine) = &self.machine {
            args.push("-M".to_string());
            args.push(machine.clone());
        }
        if let Some(cpu) = &self.cpu {
            args.push("-cpu".to_string());
            args.push(cpu.clone());
        }
        if let Some(dev) = &self.vga_device {
            // Suppress QEMU's default VGA, then attach the requested
            // device (dev may carry its own ",prop=..." suffix).
            args.push("-vga".to_string());
            args.push("none".to_string());
            args.push("-device".to_string());
            args.push(dev.clone());
        }
        if let Some(cdrom) = &self.cdrom {
            args.push("-drive".to_string());
            args.push(format!(
                "file={},media=cdrom,if=ide,index=2,readonly=on",
                cdrom.display()
            ));
        }
        if let Some(disk) = &self.disk {
            args.push("-drive".to_string());
            args.push(format!(
                "file={},if=ide,index=0,format=qcow2",
                disk.display()
            ));
        }
        if let Some(port) = self.adb_hostfwd_port {
            args.push("-netdev".to_string());
            args.push(format!("user,id=n0,hostfwd=tcp::{port}-10.0.2.15:5555"));
            args.push("-device".to_string());
            let dev = self.net_device.as_deref().unwrap_or("virtio-net-pci");
            args.push(format!("{dev},netdev=n0"));
        }
        if let Some(dev) = &self.audio_device {
            // Silent backend (no host audio hardware needed, deterministic
            // in headless runs) — the guest still enumerates the device.
            args.push("-audiodev".to_string());
            args.push("none,id=snd0".to_string());
            match dev.as_str() {
                "ac97" | "AC97" => {
                    args.push("-device".to_string());
                    args.push("AC97,audiodev=snd0".to_string());
                }
                "intel-hda" | "hda" => {
                    args.push("-device".to_string());
                    args.push("intel-hda,id=hda0".to_string());
                    args.push("-device".to_string());
                    args.push("hda-duplex,bus=hda0.0,audiodev=snd0".to_string());
                }
                other => {
                    args.push("-device".to_string());
                    args.push(format!("{other},audiodev=snd0"));
                }
            }
        }
        if self.usb_tablet && !self.headless {
            // Experimental touch path (see `usb_tablet`): the xhci
            // controller provides the USB bus the tablet attaches to.
            args.push("-device".to_string());
            args.push("qemu-xhci".to_string());
            args.push("-device".to_string());
            args.push("usb-tablet".to_string());
        }
        args
    }
}

/// A located `qemu-system-x86_64` binary and its reported version.
#[derive(Debug, Clone)]
pub struct QemuInfo {
    /// Binary path that answered `--version`; may be a bare name
    /// resolved through PATH when spawned.
    pub path: PathBuf,
    /// First line of the binary's `--version` output.
    pub version_line: String,
}

fn version_of(candidate: &Path) -> Option<String> {
    let mut cmd = Command::new(candidate);
    cmd.arg("--version");
    // --version probes run one console-subsystem binary per candidate
    // (qemu-system/adb); from a windowed parent each would otherwise
    // flash its own console window. Output is already piped by
    // `.output()`, so CREATE_NO_WINDOW only suppresses the window.
    apply_no_window(&mut cmd);
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines().next().map(|s| s.trim().to_string())
}

/// Locate qemu-system-x86_64, trying in order: `$ZERO_SAIL_QEMU`, then
/// legacy `$FGO_EMU_QEMU` (each pushed if set, validity decided by
/// probing), the bare `qemu-system-x86_64(.exe)` name resolved via
/// PATH, then well-known installs (`C:\Program Files\qemu\...` on
/// Windows; `/usr/bin`, `/usr/local/bin`, `/opt/homebrew/bin` elsewhere).
/// The first candidate whose `--version` succeeds wins; `None` if none do.
pub fn locate_qemu() -> Option<QemuInfo> {
    let mut candidates: Vec<PathBuf> = Vec::new();

    for var in ["ZERO_SAIL_QEMU", "FGO_EMU_QEMU"] {
        if let Ok(p) = std::env::var(var) {
            candidates.push(PathBuf::from(p));
        }
    }

    let exe_name = if cfg!(windows) {
        "qemu-system-x86_64.exe"
    } else {
        "qemu-system-x86_64"
    };
    // Bare name => resolved via PATH by the OS when spawned.
    candidates.push(PathBuf::from(exe_name));

    if cfg!(windows) {
        candidates.push(PathBuf::from(
            r"C:\Program Files\qemu\qemu-system-x86_64.exe",
        ));
    } else {
        candidates.push(PathBuf::from("/usr/bin/qemu-system-x86_64"));
        candidates.push(PathBuf::from("/usr/local/bin/qemu-system-x86_64"));
        candidates.push(PathBuf::from("/opt/homebrew/bin/qemu-system-x86_64"));
    }

    for cand in candidates {
        if let Some(version_line) = version_of(&cand) {
            return Some(QemuInfo {
                path: cand,
                version_line,
            });
        }
    }
    None
}

/// Windows `CREATE_NO_WINDOW` creation flag (0 elsewhere): spawn a
/// console-subsystem child (`qemu-system-*.exe`, `qemu-img.exe`,
/// `adb.exe`) without allocating a console window for it. Without this,
/// a windowed (GUI) parent gets a NEW visible console window for the
/// child that stays open next to QEMU's SDL window for the child's
/// whole lifetime; from a terminal parent the child merely shares
/// that console, which is why the extra window only shows up when
/// zero-sail itself is launched windowed (double-clicked .exe).
#[allow(dead_code)] // referenced only by the Windows apply path / tests elsewhere
fn no_window_creation_flags() -> u32 {
    if cfg!(windows) {
        0x0800_0000 // CREATE_NO_WINDOW
    } else {
        0
    }
}

/// Apply `CREATE_NO_WINDOW` on Windows; no-op elsewhere
/// (`CommandExt::creation_flags` is Windows-only).
#[cfg(windows)]
fn apply_no_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(no_window_creation_flags());
}
#[cfg(not(windows))]
fn apply_no_window(_cmd: &mut Command) {}

/// Drain one piped QEMU stdio stream to `dst` on a side thread until
/// EOF (QEMU exit). Write errors are discarded (e.g. a windowed
/// parent whose stderr handle goes nowhere) so a broken sink can
/// never block QEMU on a full pipe buffer.
fn forward_piped_stdio<R, W>(mut src: R, mut dst: W)
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
{
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match src.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let _ = dst.write_all(&buf[..n]);
                    let _ = dst.flush();
                }
            }
        }
    });
}

/// Windows stdio for a QEMU spawn: stdin from null, stdout/stderr
/// piped (forwarded to our own stdout/stderr by `spawn_qemu`). With
/// `CREATE_NO_WINDOW` the child gets no console of its own, so the
/// pipes — not inherited console handles, whose behaviour under
/// `CREATE_NO_WINDOW` is unreliable — carry its diagnostics. The
/// serial log (file or socket) and QMP are QEMU args/sockets, not
/// stdio, so neither flow is affected. No-op on non-Windows, where
/// stdio stays inherited exactly as before.
#[cfg(windows)]
fn configure_qemu_stdio(cmd: &mut Command) {
    use std::process::Stdio;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    apply_no_window(cmd);
}
#[cfg(not(windows))]
fn configure_qemu_stdio(_cmd: &mut Command) {}

/// Default host-RAM guard margin in MiB for the warn-only mode
/// (`ram_guard_gb == None`): warn when available RAM drops below
/// guest + this margin. 4 GiB leaves headroom for other host
/// applications (e.g. a concurrently running game on a 32 GiB host
/// launching an 8192 MiB guest) without ever refusing a spawn.
pub const DEFAULT_RAM_GUARD_MARGIN_MB: u64 = 4096;

/// Host memory snapshot for the RAM guard, in MiB. Physical figures
/// come from `host_ram` via sysinfo; `commit_available_mb` (Windows
/// only) from `commit_available_mb` via `GlobalMemoryStatusEx`. Tests
/// construct it directly so the guard logic needs no sysinfo mock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostRam {
    /// Total physical RAM in MiB.
    pub total_mb: u64,
    /// Available physical RAM in MiB (sysinfo `available_memory`:
    /// memory immediately reusable without writing to disk — on
    /// Windows the standby+free+zero lists, so cached/standby pages
    /// do not masquerade as pressure).
    pub available_mb: u64,
    /// Commit headroom in MiB: what the OS will still grant against
    /// the commit limit (pagefile + RAM). `None` off Windows or when
    /// `GlobalMemoryStatusEx` fails — the guard then falls back to
    /// physical-only, exactly as before. This is the figure a QEMU
    /// `-m` allocation actually draws from: the host once had 2.6 GiB
    /// physical free but only 1.6 GiB commit free, and QEMU died
    /// with `cannot set up guest memory 'pc.ram'` for a 2048 MiB
    /// guest while the physical-only guard merely warned. With a
    /// large pagefile, physical pressure alone is a paging slowdown
    /// (advisory NOTE), never a spawn blocker — commit is the
    /// verdict's input whenever it is known.
    pub commit_available_mb: Option<u64>,
}

/// Verdict of the pure RAM-guard predicate (`ram_guard_verdict`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RamGuardVerdict {
    /// Available RAM covers guest + margin.
    Ok,
    /// Available RAM is below guest + margin but spawn is not strict
    /// (warn-only default): log a WARNING step and continue.
    Warn,
    /// Available RAM is below guest + margin and strict mode is on
    /// (`--ram-guard-gb` was given): refuse the spawn.
    Refuse,
}

/// Pure RAM-guard predicate: `Ok` when `available_mb` covers
/// `guest_mb + margin_mb`, else `Refuse` in strict mode or `Warn` in
/// warn-only mode. Saturating addition keeps absurd margins (e.g.
/// `--ram-guard-gb 18446744073709551615`) panic-free — they simply
/// refuse/warn. Equality passes (the comparison is strictly `<`).
pub fn ram_guard_verdict(
    available_mb: u64,
    guest_mb: u64,
    margin_mb: u64,
    strict: bool,
) -> RamGuardVerdict {
    if available_mb >= guest_mb.saturating_add(margin_mb) {
        RamGuardVerdict::Ok
    } else if strict {
        RamGuardVerdict::Refuse
    } else {
        RamGuardVerdict::Warn
    }
}

/// Effective (`margin_mb`, `strict`) for a config: `--ram-guard-gb N`
/// becomes a strict `N` GiB margin; unset is the warn-only default
/// margin.
fn ram_guard_margin(cfg: &QemuConfig) -> (u64, bool) {
    match cfg.ram_guard_gb {
        Some(gb) => (gb.saturating_mul(1024), true),
        None => (DEFAULT_RAM_GUARD_MARGIN_MB, false),
    }
}

/// Read host total/available RAM via sysinfo, cheaply: `System::new()`
/// plus `refresh_memory()` only (no process/CPU/disk enumeration like
/// probe's `System::new_all()` — see `probe::recommended_accel_only`
/// for why non-probe paths avoid `new_all`). Plus the Windows commit
/// headroom via `commit_available_mb` (`None` elsewhere). `None` when
/// sysinfo reports no total (unsupported/broken): the guard then
/// fails open with a step note rather than blocking every launch.
fn host_ram() -> Option<HostRam> {
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    let total_mb = sys.total_memory() / (1024 * 1024);
    if total_mb == 0 {
        return None;
    }
    Some(HostRam {
        total_mb,
        available_mb: sys.available_memory() / (1024 * 1024),
        commit_available_mb: commit_available_mb(),
    })
}

/// Windows commit headroom in MiB via raw `GlobalMemoryStatusEx`
/// (kernel32, no new crate deps): `ullAvailPageFile` is uncommitted
/// memory — commit limit minus current commit charge — the pool a QEMU
/// `-m` allocation draws from on Windows. `None` when the call fails
/// (fail open: the guard then uses physical available only). Off
/// Windows there is no commit charge to measure, so always `None` and
/// the behavior is unchanged.
#[cfg(windows)]
fn commit_available_mb() -> Option<u64> {
    #[repr(C)]
    #[derive(Default)]
    struct MemoryStatusEx {
        dw_length: u32,
        dw_memory_load: u32,
        _ull_total_phys: u64,
        _ull_avail_phys: u64,
        _ull_total_page_file: u64,
        ull_avail_page_file: u64,
        _rest: [u64; 3],
    }
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(lpbuffer: *mut MemoryStatusEx) -> i32;
    }
    let mut status = MemoryStatusEx {
        dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
        ..MemoryStatusEx::default()
    };
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return None;
    }
    Some(status.ull_avail_page_file / (1024 * 1024))
}

#[cfg(not(windows))]
fn commit_available_mb() -> Option<u64> {
    None
}

/// RAM-guard check run by every spawning entry point immediately before
/// `spawn_qemu` (it cannot live inside `spawn_qemu`: that funnel
/// returns `io::Result<Child>` and owns no step list, while the
/// callers own the `steps` evidence joined into summaries/errors —
/// same split as the "launching" step each caller already pushes).
/// Always pushes a `host RAM: total X GiB, physical free Y GiB, commit
/// free Z GiB; guest N MiB` step when `host` is known (the commit
/// figure only when measurable). The warn/refuse verdict runs on the
/// spawn constraint — commit headroom when known (QEMU's `-m` draws
/// from the commit pool; physical pressure alone only pages the
/// guest), physical available otherwise. Warn-only mode below
/// guest+margin pushes a WARNING step and continues; strict mode
/// (`--ram-guard-gb`) instead returns `Err(refusal)` (the info step
/// is already pushed, so callers join `steps` + refusal exactly like
/// the loadvm refusal). When commit is known and ample but physical
/// free is below guest+margin, an extra NOTE step says the guest RAM
/// will be pagefile-backed (paging slowdown; spawn still fine).
/// `host: None` (sysinfo unavailable) pushes a skipped note and passes
/// — fail open, documented in `host_ram`. `host` is a parameter so
/// tests inject synthetic values (no sysinfo mock needed).
fn ram_guard_check(
    cfg: &QemuConfig,
    host: Option<HostRam>,
    steps: &mut Vec<String>,
) -> Result<(), String> {
    let Some(host) = host else {
        steps.push(
            "host RAM: unavailable (sysinfo reported no memory); RAM guard skipped".to_string(),
        );
        return Ok(());
    };
    let guest_mb = u64::from(cfg.memory_mb);
    let (margin_mb, strict) = ram_guard_margin(cfg);
    // The spawn constraint: QEMU's `-m` allocation draws from the
    // commit pool (pagefile + RAM) on Windows — that is the ceiling
    // the `cannot set up guest memory 'pc.ram'` failure hits. Physical
    // pressure alone never blocks a spawn; it only pages the guest
    // (advisory NOTE below). Commit unknown (non-Windows / FFI
    // failure) → physical drives the verdict, exactly as before.
    let (spawn_mb, commit_known) = match host.commit_available_mb {
        Some(commit_mb) => (commit_mb, true),
        None => (host.available_mb, false),
    };
    if commit_known {
        steps.push(format!(
            "host RAM: total {:.1} GiB, physical free {:.1} GiB, commit free {:.1} GiB; guest {} MiB",
            host.total_mb as f64 / 1024.0,
            host.available_mb as f64 / 1024.0,
            spawn_mb as f64 / 1024.0,
            guest_mb
        ));
    } else {
        steps.push(format!(
            "host RAM: total {:.1} GiB, physical free {:.1} GiB; guest {} MiB",
            host.total_mb as f64 / 1024.0,
            host.available_mb as f64 / 1024.0,
            guest_mb
        ));
    }
    match ram_guard_verdict(spawn_mb, guest_mb, margin_mb, strict) {
        RamGuardVerdict::Ok => {
            if commit_known && host.available_mb < guest_mb.saturating_add(margin_mb) {
                steps.push(format!(
                    "NOTE: host physical RAM free ({:.1} GiB) is below guest {} MiB + {} MiB \
                     margin; guest RAM will be backed largely by the pagefile — expect paging \
                     slowdown (commit free {:.1} GiB is sufficient to spawn)",
                    host.available_mb as f64 / 1024.0,
                    guest_mb,
                    margin_mb,
                    spawn_mb as f64 / 1024.0
                ));
            }
            Ok(())
        }
        RamGuardVerdict::Warn => {
            if commit_known {
                steps.push(format!(
                    "WARNING: host commit free ({:.1} GiB) is below guest {} MiB + {} MiB \
                     margin; QEMU draws guest RAM from commit (pagefile + RAM) — consider \
                     freeing commit (close apps, grow pagefile) or lowering --memory",
                    spawn_mb as f64 / 1024.0,
                    guest_mb,
                    margin_mb
                ));
            } else {
                steps.push(format!(
                    "WARNING: host available RAM ({:.1} GiB) may pressure other applications: \
                     below guest {} MiB + {} MiB margin; consider freeing RAM or lowering --memory",
                    spawn_mb as f64 / 1024.0,
                    guest_mb,
                    margin_mb
                ));
            }
            Ok(())
        }
        RamGuardVerdict::Refuse => {
            if commit_known {
                Err(format!(
                    "refusing to spawn QEMU: host commit free ({} MiB) is below guest \
                     {} MiB + --ram-guard-gb {} GiB margin ({} MiB); free commit (close apps, \
                     grow pagefile), lower --memory, or lower --ram-guard-gb and retry",
                    spawn_mb,
                    guest_mb,
                    cfg.ram_guard_gb.unwrap_or(0),
                    margin_mb
                ))
            } else {
                Err(format!(
                    "refusing to spawn QEMU: host available RAM ({} MiB) is below guest \
                     {} MiB + --ram-guard-gb {} GiB margin ({} MiB); free host RAM, lower \
                     --memory, or lower --ram-guard-gb and retry",
                    spawn_mb,
                    guest_mb,
                    cfg.ram_guard_gb.unwrap_or(0),
                    margin_mb
                ))
            }
        }
    }
}

/// Spawn QEMU with the given config. On Windows the child is spawned
/// with `CREATE_NO_WINDOW` and piped stdio forwarded to this
/// process's stdout/stderr (see `configure_qemu_stdio`), so QEMU's
/// own errors (e.g. a WHPX failure) stay visible in our terminal —
/// when we have one — without a second console window appearing
/// next to the SDL window. Elsewhere stdout/stderr are inherited.
/// Callers run `ram_guard_check` immediately before calling (the
/// host-RAM step / refusal lives in their step list); `plan` and
/// `probe` never call this, so they never warn or refuse.
pub fn spawn_qemu(binary: &Path, cfg: &QemuConfig) -> std::io::Result<Child> {
    let mut cmd = Command::new(binary);
    cmd.args(cfg.build_args());
    configure_qemu_stdio(&mut cmd);
    let mut child = cmd.spawn()?;
    if let Some(out) = child.stdout.take() {
        forward_piped_stdio(out, std::io::stdout());
    }
    if let Some(err) = child.stderr.take() {
        forward_piped_stdio(err, std::io::stderr());
    }
    Ok(child)
}

/// Minimal QMP (QEMU Monitor Protocol) client over TCP.
///
/// Protocol assumptions this client relies on: `connect` reads (but does
/// not negotiate) the greeting JSON line; the caller must then execute
/// `qmp_capabilities` on each fresh connection before any other command
/// (every call site here does, then optionally `quit` at the end).
/// Messages are one JSON object per line; `execute`/`execute_with_args`
/// loop past async event objects until a `return` (success) or `error`
/// object arrives, and EOF before either is an error. Long-running
/// commands (e.g. `savevm`) raise the timeout via `set_read_timeout`.
pub struct QmpClient {
    writer: TcpStream,
    reader: BufReader<TcpStream>,
    greeting: serde_json::Value,
}

impl QmpClient {
    /// Connect to the QMP server on `port`, retrying for up to 15 s
    /// while QEMU starts; fails fast if `child` exits first. Sets a 10 s
    /// read timeout, reads the greeting line, and requires it to carry
    /// a `QMP` key. Does not negotiate capabilities (see type docs).
    pub fn connect(port: u16, child: &mut Child) -> Result<Self, Box<dyn std::error::Error>> {
        let addr = format!("127.0.0.1:{port}");
        let deadline = Instant::now() + Duration::from_secs(15);
        let stream = loop {
            match TcpStream::connect(&addr) {
                Ok(s) => break s,
                Err(e) => {
                    if let Some(status) = child.try_wait()? {
                        return Err(
                            format!("QEMU exited early ({status}) while waiting for QMP at {addr}")
                                .into(),
                        );
                    }
                    if Instant::now() >= deadline {
                        return Err(format!("timed out connecting to QMP at {addr}: {e}").into());
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        };
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        let writer = stream.try_clone()?;
        let mut client = Self {
            writer,
            reader: BufReader::new(stream),
            greeting: serde_json::Value::Null,
        };
        client.greeting = client.read_message()?;
        if client.greeting.get("QMP").is_none() {
            return Err(format!("expected QMP greeting, got {}", client.greeting).into());
        }
        Ok(client)
    }

    /// Raise/lower the socket timeouts (e.g. savevm can take minutes
    /// writing a multi-GiB VM state; the connect default is 10 s).
    pub fn set_read_timeout(&mut self, timeout: Duration) {
        let _ = self.writer.set_read_timeout(Some(timeout));
        let _ = self.reader.get_ref().set_read_timeout(Some(timeout));
    }

    fn read_message(&mut self) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            return Err("QMP connection closed".into());
        }
        Ok(serde_json::from_str(&line)?)
    }

    /// Execute a QMP command with arguments, skipping async events,
    /// returning the `return` value.
    pub fn execute_with_args(
        &mut self,
        command: &str,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
        writeln!(
            self.writer,
            "{}",
            serde_json::json!({"execute": command, "arguments": arguments})
        )?;
        self.writer.flush()?;
        loop {
            let msg = self.read_message()?;
            if msg.get("event").is_some() {
                continue;
            }
            if let Some(v) = msg.get("return") {
                return Ok(v.clone());
            }
            if let Some(e) = msg.get("error") {
                return Err(format!("QMP {command} failed: {e}").into());
            }
        }
    }

    /// Execute a QMP command, skipping async events, returning the `return` value.
    pub fn execute(
        &mut self,
        command: &str,
    ) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
        writeln!(self.writer, "{}", serde_json::json!({"execute": command}))?;
        self.writer.flush()?;
        loop {
            let msg = self.read_message()?;
            if msg.get("event").is_some() {
                continue;
            }
            if let Some(v) = msg.get("return") {
                return Ok(v.clone());
            }
            if let Some(e) = msg.get("error") {
                return Err(format!("QMP {command} failed: {e}").into());
            }
        }
    }

    /// QEMU version (`major.minor.micro`) from the greeting read at
    /// connect time; `"unknown"` if the greeting lacks it.
    pub fn greeting_version(&self) -> String {
        match self.greeting.pointer("/QMP/version/qemu") {
            Some(v) => format!(
                "{}.{}.{}",
                v.get("major").and_then(|x| x.as_u64()).unwrap_or(0),
                v.get("minor").and_then(|x| x.as_u64()).unwrap_or(0),
                v.get("micro").and_then(|x| x.as_u64()).unwrap_or(0)
            ),
            None => "unknown".to_string(),
        }
    }
}

/// Smoke test: spawn QEMU with no guest/disk, connect QMP, query status and
/// version, then quit cleanly. Proves exe -> QEMU -> hypervisor works
/// (on Windows, QEMU internally creates and destroys the WHP partition).
/// The QMP `quit` is best-effort, but the child is always waited on (10 s
/// deadline, then killed) before the step summary is returned.
pub fn run_smoke(cfg: &QemuConfig) -> Result<String, Box<dyn std::error::Error>> {
    let info = locate_qemu()
        .ok_or("qemu-system-x86_64 not found (see `check-qemu` for install hints)")?;
    let mut steps = vec![format!(
        "launching {} (-accel {}, -m {} MiB, display {})",
        info.path.display(),
        cfg.accel,
        cfg.memory_mb,
        cfg.display_arg()
    )];
    if let Err(refusal) = ram_guard_check(cfg, host_ram(), &mut steps) {
        return Err(format!("{}\n{refusal}", steps.join("\n")).into());
    }
    let mut child = spawn_qemu(&info.path, cfg)?;

    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        let mut qmp = QmpClient::connect(cfg.qmp_port, &mut child)?;
        steps.push(format!("QMP connected (QEMU {})", qmp.greeting_version()));
        qmp.execute("qmp_capabilities")?;
        steps.push("capabilities negotiated".to_string());
        let status = qmp.execute("query-status")?;
        steps.push(format!("query-status: {status}"));
        let version = qmp.execute("query-version")?;
        steps.push(format!("query-version: {version}"));
        let _ = qmp.execute("quit");
        Ok(())
    })();

    // Wait for the child to exit (deadline), killing it if it refuses.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut exited = None;
    loop {
        if let Some(status) = child.try_wait()? {
            exited = Some(status);
            break;
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if exited.is_none() {
        let _ = child.kill();
        let _ = child.wait();
        return Err(match result {
            Err(e) => e,
            Ok(()) => "QEMU did not exit after QMP quit".into(),
        });
    }
    result?;
    steps.push(format!("QEMU exited cleanly ({})", exited.unwrap()));
    steps.push("smoke OK: no guest was booted (no disk image yet)".to_string());
    Ok(steps.join("\n"))
}

/// Sentinel printed by the test initramfs's /init on the serial console.
/// Its presence in the serial log is the Phase 2a pass criterion.
pub const GUEST_MARKER: &str = "ZERO-SAIL-GUEST-MARKER-OK";

fn read_log(path: &Path) -> String {
    match std::fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(_) => String::new(), // missing yet, or held open by QEMU
    }
}

fn log_tail(log: &str, n: usize) -> String {
    let lines: Vec<&str> = log.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(n);
    lines[start..]
        .iter()
        .map(|l| format!("  | {l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Ask a still-running QEMU to quit over QMP. Best-effort: returns whether
/// the quit command was delivered.
fn try_qmp_quit(cfg: &QemuConfig, child: &mut Child) -> bool {
    let attempt = (|| -> Result<(), Box<dyn std::error::Error>> {
        let mut qmp = QmpClient::connect(cfg.qmp_port, child)?;
        qmp.execute("qmp_capabilities")?;
        let _ = qmp.execute("quit");
        Ok(())
    })();
    attempt.is_ok()
}

/// Wait up to `wait` for `child` to exit; returns its status if it did.
fn wait_for_exit(child: &mut Child, wait: Duration) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + wait;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(_) => return None,
        }
    }
}

/// Phase 2a: boot a tiny Linux kernel+initramfs guest and verify, from its
/// serial log, that guest code executed (the initramfs /init prints
/// `GUEST_MARKER` and powers off). On failure the tail of the serial log is
/// included in the error so the reason (panic, missing driver, ...) is visible.
/// `cfg.serial_log` defaults to `images/linux-boot.log` and is removed
/// before spawning; polling ends on the marker, guest exit, or `timeout`.
/// Shutdown then escalates: self-poweroff (5 s) -> QMP quit (5 s) -> kill.
pub fn run_linux_boot(
    cfg: &QemuConfig,
    timeout: Duration,
) -> Result<String, Box<dyn std::error::Error>> {
    let kernel = cfg
        .kernel
        .as_ref()
        .ok_or("boot-linux requires a kernel path")?;
    let initrd = cfg
        .initrd
        .as_ref()
        .ok_or("boot-linux requires an initrd path")?;
    for (label, path) in [("kernel", kernel), ("initrd", initrd)] {
        if !path.exists() {
            return Err(format!(
                "{label} not found: {} (prepare it with: python scripts/prepare-linux-smoke.py)",
                path.display()
            )
            .into());
        }
    }
    let mut cfg = cfg.clone();
    if cfg.serial_log.is_none() {
        cfg.serial_log = Some(PathBuf::from("images/linux-boot.log"));
    }
    let serial_log = cfg.serial_log.clone().unwrap();
    if let Some(parent) = serial_log.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let _ = std::fs::remove_file(&serial_log);

    let info = locate_qemu()
        .ok_or("qemu-system-x86_64 not found (see `check-qemu` for install hints)")?;
    let mut steps = vec![format!(
        "launching {} (-accel {}, -m {} MiB, kernel {}, initrd {})",
        info.path.display(),
        cfg.accel,
        cfg.memory_mb,
        kernel.display(),
        initrd.display()
    )];
    if let Err(refusal) = ram_guard_check(&cfg, host_ram(), &mut steps) {
        return Err(format!("{}\n{refusal}", steps.join("\n")).into());
    }
    let mut child = spawn_qemu(&info.path, &cfg)?;

    // Poll: marker seen, guest exited on its own (poweroff/panic), or timeout.
    let deadline = Instant::now() + timeout;
    let mut marker_seen = false;
    let mut exited: Option<std::process::ExitStatus> = None;
    loop {
        if read_log(&serial_log).contains(GUEST_MARKER) {
            marker_seen = true;
            break;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                exited = Some(status);
                break;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            Err(e) => return Err(format!("waiting on QEMU failed: {e}").into()),
        }
    }

    // Shut QEMU down: it should power off by itself after the marker; if it
    // is still running (marker path), ask via QMP; last resort, kill.
    if exited.is_none() {
        exited = wait_for_exit(&mut child, Duration::from_secs(5));
    }
    if exited.is_none() {
        steps.push("guest still running; sending QMP quit".to_string());
        let _ = try_qmp_quit(&cfg, &mut child);
        exited = wait_for_exit(&mut child, Duration::from_secs(5));
    }
    if exited.is_none() {
        let _ = child.kill();
        let _ = child.wait();
        steps.push("QMP quit failed; killed QEMU".to_string());
    }

    let log = read_log(&serial_log);
    let line_count = log.lines().count();
    // One last check: the marker may have landed just as the guest powered off.
    if !marker_seen && log.contains(GUEST_MARKER) {
        marker_seen = true;
    }
    steps.push(format!(
        "serial log: {} ({} lines)",
        serial_log.display(),
        line_count
    ));
    match exited {
        Some(status) => steps.push(format!("QEMU exited ({status})")),
        None => steps.push("QEMU did not exit".to_string()),
    }
    let tail = log_tail(&log, 15);

    if marker_seen {
        steps.push(format!("guest marker seen: {GUEST_MARKER}"));
        steps.push("last serial lines:\n".to_string() + &tail);
        steps.push("boot-linux OK: guest Linux executed under the hypervisor".to_string());
        Ok(steps.join("\n"))
    } else {
        Err(format!(
            "{}\nmarker {GUEST_MARKER} NOT seen within {}s\nlast serial lines:\n{}",
            steps.join("\n"),
            timeout.as_secs(),
            tail
        )
        .into())
    }
}

/// Run a command capturing combined output, killing it after `timeout`.
/// Returns (exit status, stdout+stderr) or None if it timed out / failed to start.
/// Output goes to temp files (not pipes) so a chatty child (e.g. `logcat -d`)
/// can't deadlock on a full pipe buffer while we poll try_wait.
pub(crate) fn run_with_timeout(
    cmd: &mut Command,
    timeout: Duration,
) -> Option<(std::process::ExitStatus, String)> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let out_path = std::env::temp_dir().join(format!(
        "zero-sail-cmd-{}-{stamp}.out",
        std::process::id()
    ));
    let err_path = out_path.with_extension("err");
    let out_file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&out_path)
        .ok()?;
    let err_file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&err_path)
        .ok()?;
    cmd.stdout(out_file).stderr(err_file);
    // adb/qemu-img are console-subsystem binaries whose output already
    // goes to the temp files above; CREATE_NO_WINDOW (Windows) keeps
    // a windowed parent from flashing a console window for each.
    apply_no_window(cmd);
    let mut child = cmd.spawn().ok()?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = std::fs::remove_file(&out_path);
                    let _ = std::fs::remove_file(&err_path);
                    return None;
                }
                // 15 ms poll: ~200 spawns/run means the old 100 ms
                // quantization added ~50 ms average overshoot each.
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => {
                let _ = std::fs::remove_file(&out_path);
                let _ = std::fs::remove_file(&err_path);
                return None;
            }
        }
    };
    let _ = child.wait();
    let mut text = std::fs::read(&out_path)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    if let Ok(b) = std::fs::read(&err_path) {
        text.push_str(&String::from_utf8_lossy(&b));
    }
    let _ = std::fs::remove_file(&out_path);
    let _ = std::fs::remove_file(&err_path);
    Some((status, text))
}

/// Locate adb, trying in order: `$ZERO_SAIL_ADB`, then legacy
/// `$FGO_EMU_ADB` (each pushed if set), the bare `adb`/`adb.exe` name
/// resolved via PATH, then — on Windows only — every
/// `Google.PlatformTools*` package under
/// `%LOCALAPPDATA%\Microsoft\WinGet\Packages\...\platform-tools\`. The
/// first candidate whose `--version` succeeds wins; `None` if none do.
pub fn locate_adb() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    for var in ["ZERO_SAIL_ADB", "FGO_EMU_ADB"] {
        if let Ok(p) = std::env::var(var) {
            candidates.push(PathBuf::from(p));
        }
    }
    candidates.push(PathBuf::from(if cfg!(windows) { "adb.exe" } else { "adb" }));
    if cfg!(windows) {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let pkgs = Path::new(&local).join(r"Microsoft\WinGet\Packages");
            if let Ok(entries) = std::fs::read_dir(&pkgs) {
                for e in entries.flatten() {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if name.starts_with("Google.PlatformTools") {
                        candidates.push(e.path().join(r"platform-tools\adb.exe"));
                    }
                }
            }
        }
    }
    candidates
        .into_iter()
        .find(|c| version_of(c).is_some())
}

fn adb_run(adb: &Path, args: &[&str], timeout: Duration) -> Option<String> {
    let mut cmd = Command::new(adb);
    cmd.args(args);
    run_with_timeout(&mut cmd, timeout).map(|(_status, out)| out)
}

/// qemu-img sibling of the QEMU binary when available, else bare name (PATH).
fn qemu_img_path(qemu_binary: &Path) -> PathBuf {
    let img_name = if cfg!(windows) { "qemu-img.exe" } else { "qemu-img" };
    qemu_binary
        .parent()
        .map(|p| p.join(img_name))
        .filter(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from(img_name))
}

/// True iff `qemu-img snapshot -l <disk>` lists a snapshot named `tag`.
fn disk_has_snapshot(qemu_binary: &Path, disk: &Path, tag: &str) -> bool {
    let mut cmd = Command::new(qemu_img_path(qemu_binary));
    cmd.args(["snapshot", "-l"]).arg(disk);
    run_with_timeout(&mut cmd, Duration::from_secs(30))
        .map(|(_status, out)| out.split_whitespace().any(|w| w == tag) || out.contains(tag))
        .unwrap_or(false)
}

/// Create a fresh qcow2 disk image with qemu-img (sibling of the QEMU binary
/// when available). No-op if the image already exists.
fn ensure_qcow2(
    qemu_binary: &Path,
    disk: &Path,
    size: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    if disk.exists() {
        return Ok(());
    }
    if let Some(parent) = disk.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let mut cmd = Command::new(qemu_img_path(qemu_binary));
    cmd.args(["create", "-f", "qcow2"])
        .arg(disk)
        .arg(size);
    match run_with_timeout(&mut cmd, Duration::from_secs(30)) {
        Some((status, _)) if status.success() => Ok(()),
        Some((status, out)) => Err(format!("qemu-img create failed ({status}): {out}").into()),
        None => Err("qemu-img create timed out or could not start".into()),
    }
}

/// True iff this 512-byte sector is an ext2/3/4 superblock sector: magic
/// 0xEF53 (little-endian bytes 53 EF) at offset 56.
fn sector_has_ext_magic(sector: &[u8]) -> bool {
    sector.len() >= 58 && sector[56] == 0x53 && sector[57] == 0xEF
}

/// Read one 512-byte sector of the virtual disk via qemu-img dd to a temp
/// file. None on any failure. NOTE: `qemu-img dd skip=` silently produces
/// empty output on this QEMU build (verified), so read from the start in
/// 1 MiB blocks and slice — sequential reads work.
fn read_disk_sector(qemu_binary: &Path, disk: &Path, sector: u64) -> Option<Vec<u8>> {
    let tmp = std::env::temp_dir().join(format!(
        "zero-sail-sector-{}-{sector}.bin",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&tmp);
    let blocks = ((sector + 1) * 512).div_ceil(1_048_576).max(1);
    let mut cmd = Command::new(qemu_img_path(qemu_binary));
    cmd.args([
        "dd",
        "-f",
        "qcow2",
        "-O",
        "raw",
        "bs=1048576",
        &format!("count={blocks}"),
    ])
    .arg(format!("if={}", disk.display()))
    .arg(format!("of={}", tmp.display()));
    let ok = match run_with_timeout(&mut cmd, Duration::from_secs(30)) {
        Some((status, _)) => status.success(),
        None => false,
    };
    let data = if ok { std::fs::read(&tmp).ok() } else { None };
    let _ = std::fs::remove_file(&tmp);
    let start = (sector * 512) as usize;
    data.and_then(|d| d.get(start..start + 512).map(|s| s.to_vec()))
}

/// True iff the DATA disk needs (re)formatting: no ext4 superblock where the
/// formatter puts it (partition at sector 2048; superblock magic in sector
/// 2050). Android's initrd mounts DATA= verbatim, so only a disk we already
/// formatted (superblock present) is safe to boot as-is. A half-formatted
/// disk (MBR written, mke2fs failed) correctly reads as needing format.
/// Conservative: qemu-img failures read as "has filesystem" (never wipe).
fn disk_needs_format(qemu_binary: &Path, disk: &Path) -> bool {
    match read_disk_sector(qemu_binary, disk, 2050) {
        Some(sector) => !sector_has_ext_magic(&sector),
        None => {
            eprintln!(
                "qemu-img dd failed for {}; assuming it is formatted (no formatting)",
                disk.display()
            );
            false
        }
    }
}

/// Sentinel printed by the formatter initramfs after /dev/sda1 is made.
pub const DATA_FORMAT_MARKER: &str = "ZERO-SAIL-DATA-FORMATTED";

/// Partition + ext4-format a blank data disk by booting the Phase 2a Alpine
/// guest with the `zero-sail-format-data` cmdline token (its /init writes a
/// single Linux MBR partition at sector 2048 and runs BusyBox mke2fs, then
/// powers off). Android-x86's initrd mounts DATA= verbatim with no
/// formatting fallback, so the disk must arrive pre-formatted. One-shot:
/// the sole caller gates this on `disk_needs_format` (no ext superblock
/// magic at sector 2050; qemu-img read failures count as formatted).
fn format_data_disk(
    qemu_binary: &Path,
    accel: &str,
    qmp_port: u16,
    disk: &Path,
) -> Result<String, Box<dyn std::error::Error>> {
    let kernel = PathBuf::from("images/vmlinuz-virt");
    let initrd = PathBuf::from("images/initramfs-busybox.cpio.gz");
    for (label, path) in [("kernel", &kernel), ("initrd", &initrd)] {
        if !path.exists() {
            return Err(format!(
                "formatter guest {label} not found: {} (prepare it with: python scripts/prepare-linux-smoke.py)",
                path.display()
            )
            .into());
        }
    }
    let serial_log = PathBuf::from("images/format-data.log");
    if let Some(parent) = serial_log.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let _ = std::fs::remove_file(&serial_log);
    let cfg = QemuConfig {
        accel: accel.to_string(),
        memory_mb: 1024,
        smp: 2,
        qmp_port,
        kernel: Some(kernel),
        initrd: Some(initrd),
        append: Some("console=ttyS0 panic=-1 zero-sail-format-data".to_string()),
        serial_log: Some(serial_log.clone()),
        no_reboot: true,
        disk: Some(disk.to_path_buf()),
        ..QemuConfig::default()
    };
    // Up to three boots: boot 1 writes the MBR and powers off with
    // ZERO-SAIL-MBR-WRITTEN (the running kernel cannot register the new
    // partition, and guest reboot trips a WHPX VP-exit bug); boot 2 then
    // sees /dev/sda1 at probe time and formats it.
    for boot in 1..=3u32 {
        let _ = std::fs::remove_file(&serial_log);
        let mut child = spawn_qemu(qemu_binary, &cfg)?;
        let deadline = Instant::now() + Duration::from_secs(150);
        let mut exited: Option<std::process::ExitStatus> = None;
        loop {
            if read_log(&serial_log).contains(DATA_FORMAT_MARKER) {
                break;
            }
            match child.try_wait() {
                Ok(Some(status)) => {
                    exited = Some(status);
                    break;
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
                Err(e) => return Err(format!("waiting on QEMU failed: {e}").into()),
            }
        }
        if exited.is_none() {
            exited = wait_for_exit(&mut child, Duration::from_secs(5));
        }
        if exited.is_none() {
            let _ = try_qmp_quit(&cfg, &mut child);
            exited = wait_for_exit(&mut child, Duration::from_secs(5));
        }
        if exited.is_none() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let log = read_log(&serial_log);
        if log.contains(DATA_FORMAT_MARKER) {
            return Ok(format!(
                "formatted blank data disk {} as ext4 DATA= partition after {boot} formatter boot(s) (guest sentinel {DATA_FORMAT_MARKER}; log {})",
                disk.display(),
                serial_log.display()
            ));
        }
        if log.contains("ZERO-SAIL-MBR-WRITTEN") {
            continue;
        }
        return Err(format!(
            "data-disk formatter guest (boot {boot}) did not report {DATA_FORMAT_MARKER} (log {}):\n{}",
            serial_log.display(),
            log_tail(&log, 20)
        )
        .into());
    }
    Err(format!(
        "data-disk formatter did not converge after 3 boots (log {})",
        serial_log.display()
    )
    .into())
}

/// Serial-log lines worth surfacing from the flood of kernel messages.
fn boot_highlights(log: &str) -> Vec<String> {
    const NEEDLES: &[&str] = &[
        "Android-x86",
        "system.sfs",
        "Run /init",
        "init: starting service",
        "servicemanager",
        "zygote",
        "bootanim",
        "Bootanim",
        "PowerManagerService",
        "panic",
        "Kernel panic",
        "FATAL",
        "failed to mount",
        "No such file",
    ];
    let hits: Vec<String> = log
        .lines()
        .filter(|l| NEEDLES.iter().any(|n| l.contains(n)))
        .map(|l| format!("  | {l}"))
        .collect();
    let start = hits.len().saturating_sub(25);
    hits[start..].to_vec()
}

/// Bidirectional serial link over a TCP socket to the guest console.
/// Drained output is mirrored to the serial log file and accumulated in
/// `buf` for prompt detection; `send_line` types commands into a guest shell.
struct SerialLink {
    stream: TcpStream,
    buf: String,
    log_file: std::fs::File,
}

impl SerialLink {
    fn connect(port: u16, child: &mut Child, serial_log: &Path) -> Option<Self> {
        let addr = format!("127.0.0.1:{port}");
        let deadline = Instant::now() + Duration::from_secs(15);
        let stream = loop {
            match TcpStream::connect(&addr) {
                Ok(s) => break s,
                Err(_) => {
                    if child.try_wait().ok().flatten().is_some() || Instant::now() >= deadline {
                        return None;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        };
        let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
        let _ = stream.set_nodelay(true);
        let log_file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(serial_log)
            .ok()?;
        Some(Self {
            stream,
            buf: String::new(),
            log_file,
        })
    }

    /// Read whatever is available right now (short timeout). Returns bytes read.
    fn drain(&mut self) -> usize {
        let mut total = 0;
        let mut chunk = [0u8; 8192];
        loop {
            match self.stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    total += n;
                    let _ = self.log_file.write_all(&chunk[..n]);
                    self.buf
                        .push_str(&String::from_utf8_lossy(&chunk[..n]));
                    // Keep only the tail; prompt search doesn't need full history.
                    if self.buf.len() > 1_000_000 {
                        self.buf.drain(..500_000);
                    }
                }
                Err(_) => break, // timeout (no data) or closed
            }
        }
        total
    }

    fn send_line(&mut self, line: &str) {
        let _ = self.stream.write_all(line.as_bytes());
        let _ = self.stream.write_all(b"\n");
        let _ = self.stream.flush();
    }
}

/// Commands typed into the Android-x86 serial console shell (root) once its
/// prompt appears: dump the state that decides adb-over-TCP, then make adbd
/// listen on TCP 5555 (`service.adb.tcp.port` + restart — this is the
/// standard trick; adbd re-reads the property on start).
const SERIAL_DIAG_COMMANDS: &[&str] = &[
    "echo ZERO-SAIL-SERIAL-ALIVE",
    "id",
    "getprop sys.boot_completed",
    "getprop ro.adb.secure",
    // ARM native-bridge gate (Phase 4 viability): if arm64-v8a is absent from
    // abilist64 and no bridge prop is set, the arm64-only FGO split cannot
    // install on this guest, however well everything else works.
    "getprop ro.product.cpu.abi",
    "getprop ro.product.cpu.abilist",
    "getprop ro.product.cpu.abilist64",
    "getprop ro.dalvik.vm.native.bridge",
    "getprop ro.enable.native.bridge.exec",
    "getprop ro.dalvik.vm.isa.arm",
    "getprop ro.dalvik.vm.isa.arm64",
    "date",
    // ART nativebridge bind-mounts /system/lib/arm/cpuinfo as /proc/cpuinfo
    // for ARM apps; the file is missing in the 9.0-r2 image, which makes
    // libnb log "Native bridge is disabled" and ARM .so loads fail with
    // e_machine errors. /system/lib/arm holds only cpuinfo, so a tmpfs over
    // it + a plausible ARMv7 cpuinfo is a safe runtime fix (resend-safe:
    // remounting hides the previous file, printf recreates it).
    "ls -l /system/lib/arm/ /system/lib64/x86_64/cpuinfo",
    // Only cover /system/lib/arm with tmpfs if the nativebridge service hasn't
    // mounted Houdini there (mounting over it would hide libhoudini.so).
    "ls /system/lib/arm/libhoudini.so >/dev/null 2>&1 || mount -t tmpfs tmpfs /system/lib/arm",
    "test -f /system/lib/arm/cpuinfo || printf 'Processor\\t: ARMv7 Processor rev 4 (v7l)\\nprocessor\\t: 0\\nmodel name\\t: ARMv7 Processor rev 4 (v7l)\\nBogoMIPS\\t: 38.40\\nFeatures\\t: half thumb fastmult vfp edsp neon vfpv3 tls vfpv4 idiva idivt vfma lpae evtstrm crc32\\nCPU implementer\\t: 0x41\\nCPU architecture: 7\\nCPU variant\\t: 0x0\\nCPU part\\t: 0xc07\\nCPU revision\\t: 4\\nHardware\\t: Generic\\n' > /system/lib/arm/cpuinfo",
    "ls -l /system/lib/arm/",
    // Ethernet presence test + rename fix: AOSP EthernetTracker only tracks
    // eth\\d names, which is why the NIC (renamed wifi_eth by Android-x86
    // init) is never DHCP'd or framework-registered. Renaming it to eth0
    // (ifindex unchanged, so netd table 1004 follows) may make
    // EthernetService DHCP it and register a validated default network —
    // which app-UID traffic and Unity's internetReachability check need.
    // If the service is absent this is a harmless rename; our static/route
    // setup below then targets eth0 either way.
    "service list | grep -i ethernet",
    "pm list features | grep -i ethernet",
    "dumpsys ethernet",
    // Other guests (Bliss) may name the NIC enp*; normalize to eth0 too.
    // Unmatched glob on Android-x86 is a harmless ip error.
    "for d in /sys/class/net/enp*; do n=${d##*/}; ip link set $n down; ip link set $n name eth0; done",
    "ip link set wifi_eth down",
    "ip link set wifi_eth name eth0",
    "ip link set eth0 up",
    "sleep 5",
    "ip addr show",
    "dumpsys ethernet",
    // Houdini/nativebridge state: libnb is only a shim — the boot-time
    // nativebridge service loads Intel Houdini, historically gated on
    // net.dns1 appearing (framework network/DNS), which the eth0 rename
    // above now provides. Evidence for why libnb may still be disabled.
    "getprop persist.sys.nativebridge",
    // libnb's initialize() gates on this property; unset in this image, so
    // every app process logs "Native bridge is disabled". Setting it also
    // triggers init's nativebridge service, which loads Houdini (mounted
    // sfs or download; historically gated on net.dns1 existing).
    "setprop persist.sys.nativebridge 1",
    "getprop init.svc.nativebridge",
    "getprop net.dns1",
    "ls -l /system/lib/libhoudini.so",
    "ls /system/etc/ | grep -i houdini",
    "mount | grep -iE 'houdini|sfs'",
    "cat /proc/sys/fs/binfmt_misc/arm_dyn",
    "ls -l /system/etc/houdini* /system/bin/enable_nativebridge",
    "wc -l /system/bin/enable_nativebridge; tail -n +75 /system/bin/enable_nativebridge",
    "ls -la /data/media/0/arm/ /data/arm/ 2>&1 | head -20",
    // Unity 6 nativeRender crashed parsing a null string (NumberFormatException
    // pending -> ART abort). Suspects: audio output sample-rate property or
    // display refresh-rate strings that this guest may not populate.
    "getprop | grep -iE 'audio|sample|refresh|vsync'",
    "dumpsys audio | grep -iE 'sample|rate' | head -10",
    "settings get system screen_refresh_rate; settings get global stay_on_while_plugged_in",
    "svc wifi disable",
    "sleep 2",
    "ip addr show",
    "ip rule show",
    "ip route show table all | head -60",
    // Static fallback (QEMU user-net subnet is fixed 10.0.2.0/24) in case the
    // framework stack still doesn't address the interface. `||` keeps
    // resends sane. Policy routing: fwmark-0 sockets look up
    // legacy_system/legacy_network, never main — routes must go into netd's
    // own tables (1004 already holds this interface's IPv6 routes).
    "ip addr show eth0 | grep -q 'inet ' || ip addr add 10.0.2.15/24 dev eth0",
    "for t in legacy_system legacy_network local_network 1004 main; do ip route add 10.0.2.0/24 dev eth0 table $t; ip route add default via 10.0.2.2 dev eth0 table $t; done",
    "ip route show table legacy_network",
    "ip route show table 1004",
    "setsid sh -c 'while true; do for t in legacy_system legacy_network local_network 1004 main; do ip route add 10.0.2.0/24 dev eth0 table $t 2>/dev/null; ip route add default via 10.0.2.2 dev eth0 table $t 2>/dev/null; done; sleep 3; done' </dev/null >/dev/null 2>&1 &",
    "sleep 3",
    "ip route show table legacy_network",
    // DNS for fwmark-0 (netId 0 resolver bucket) + gateway ping primes
    // slirp's ARP cache for the statically-addressed guest.
    "ndc resolver setnetdns 0 '' 10.0.2.3",
    "ping -c 3 -W 2 10.0.2.2",
    "ping -c 2 -W 2 8.8.8.8",
    "ping -c 2 -W 3 example.com",
    "netstat -an | grep 5555",
    "setprop persist.adb.tcp.port 5555",
    "setprop service.adb.tcp.port 5555",
    "stop adbd",
    "start adbd",
    "sleep 2",
    "netstat -an | grep 5555",
    "echo ZERO-SAIL-ADB-TRIGGERED",
];


/// Drain the serial socket; if the guest console shell prompt has appeared
/// and `allow_send` is set (first time, or a periodic resend — the WiFi
/// service may reset the interface/address after our first attempt), type
/// the diagnostic commands in. Returns true on the call that sent them.
fn serial_housekeeping(
    link: &mut Option<SerialLink>,
    diag_sent: &mut bool,
    allow_send: bool,
) -> bool {
    let Some(link) = link.as_mut() else {
        return false;
    };
    link.drain();
    if allow_send && link.buf.contains("console:/ #") {
        for cmd in SERIAL_DIAG_COMMANDS {
            link.send_line(cmd);
        }
        *diag_sent = true;
        return true;
    }
    false
}

/// A running Android guest session: QEMU child + serial link + adb handle.
/// Shared by `boot-android` (boot verification) and `fgo-test` (Phase 4).
pub struct AndroidSession {
    cfg: QemuConfig,
    child: Child,
    /// Auto-spawned guest touch-gesture bridge (see `spawn_mouse_bridge`);
    /// killed by `shutdown`. `None` when headless, `--no-bridge`, the
    /// script is missing, or the spawn failed.
    bridge: Option<Child>,
    serial_link: Option<SerialLink>,
    /// True once the serial diag batch has been typed at the guest root
    /// shell. Gates the root-serial diagnostics in `run_fgo_test`
    /// (pc-dump, stall snapshots, strace): guests with no such shell
    /// (e.g. Bliss) never set it, so those steps are skipped.
    serial_diag_sent: bool,
    /// When true, pump_serial stops (re)sending the diag batch — used around
    /// one-shot serial snapshots so the guest shell queue isn't flooded by
    /// a resend ahead of our line (the batch executes slowly over serial).
    suppress_diag_resend: bool,
    last_diag_sent: Option<Instant>,
    diag_announced: bool,
    adb: Option<PathBuf>,
    adb_addr: String,
    steps: Vec<String>,
    serial_log: PathBuf,
    start: Instant,
    boot_completed: bool,
    last_prop: String,
    release: String,
    model: String,
}

impl AndroidSession {
    /// Validate inputs, ensure the data disk exists, spawn QEMU, and connect
    /// the serial socket (if configured). In order: kernel/initrd/cdrom
    /// must be configured and exist; the serial log defaults to
    /// `images/android-boot.log` and is removed; a configured disk is
    /// created as 16G qcow2 if absent; a configured `loadvm` tag must
    /// already exist on the disk (fail fast instead of QEMU exiting);
    /// and if the kernel cmdline uses `DATA=` on a disk with no ext
    /// superblock, the blank disk is formatted by the Alpine formatter
    /// guest (`format_data_disk`) — already-formatted disks are reused
    /// untouched. QEMU's stdio is inherited, and the serial socket (if
    /// configured) is connected with a warning step if that fails.
    pub fn spawn(cfg: &QemuConfig) -> Result<Self, Box<dyn std::error::Error>> {
        for (label, path) in [
            ("kernel", cfg.kernel.as_ref()),
            ("initrd", cfg.initrd.as_ref()),
            ("cdrom ISO", cfg.cdrom.as_ref()),
        ] {
            match path {
                Some(p) if p.exists() => {}
                Some(p) => {
                    return Err(format!(
                        "{label} not found: {} (prepare it with: python scripts/prepare-android.py)",
                        p.display()
                    )
                    .into())
                }
                None => return Err(format!("Android boot requires a {label} path").into()),
            }
        }

        let mut cfg = cfg.clone();
        if cfg.serial_log.is_none() {
            cfg.serial_log = Some(PathBuf::from("images/android-boot.log"));
        }
        let serial_log = cfg.serial_log.clone().unwrap();
        if let Some(parent) = serial_log.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let _ = std::fs::remove_file(&serial_log);

        let info = locate_qemu()
            .ok_or("qemu-system-x86_64 not found (see `check-qemu` for install hints)")?;
        let mut steps = vec![format!(
            "launching {} (-accel {}, -m {} MiB, -smp {}, cpu {}, machine {})",
            info.path.display(),
            cfg.accel,
            cfg.memory_mb,
            cfg.smp,
            cfg.cpu.as_deref().unwrap_or("default"),
            cfg.machine.as_deref().unwrap_or("default")
        )];
        if cfg.headless {
            if let Some(dev) = cfg.vga_device.as_deref().filter(|dev| dev.contains("gl")) {
                steps.push(format!(
                    "vga device '{dev}' is GL-capable + headless: automatic -display egl-headless,gl=on (no --window needed; -display none would fail virtio-gpu-gl realize)"
                ));
                if let Some(port) = cfg.vnc_screendump_port() {
                    steps.push(format!(
                        "automatic -vnc 127.0.0.1:{port} alongside egl-headless for screendumps (QMP screendump returns 'no surface' on GL TEXTURE scanout; supervisor captures via RFB Raw with QMP as fallback; --vnc-port 0 disables)"
                    ));
                }
            }
        }
        // RAM guard before the side effects below (data-disk creation,
        // possible formatter-guest boots): a strict refusal here creates
        // no disk and spawns no QEMU. The formatter guest
        // (1024 MiB) needs no separate guard — this check, against the
        // larger main guest with the same margin, already passed.
        if let Err(refusal) = ram_guard_check(&cfg, host_ram(), &mut steps) {
            return Err(format!("{}\n{refusal}", steps.join("\n")).into());
        }

        if let Some(disk) = cfg.disk.clone() {
            ensure_qcow2(&info.path, &disk, "16G")?;
            steps.push(format!(
                "data disk: {} (16G qcow2, created if absent)",
                disk.display()
            ));
            // Restoring a snapshot that does not exist would make QEMU
            // exit immediately; fail fast with a useful message instead.
            if let Some(tag) = cfg.loadvm.as_deref() {
                if disk_has_snapshot(&info.path, &disk, tag) {
                    steps.push(format!(
                        "snapshot '{tag}' found on {}; restoring it instead of cold-booting",
                        disk.display()
                    ));
                } else {
                    return Err(format!(
                        "{}\nloadvm snapshot '{tag}' not found on {} (capture one first with --snapshot-after-boot {tag} on the same guest/accel/cpu/smp/memory config)",
                        steps.join("\n"),
                        disk.display()
                    )
                    .into());
                }
            }
            // Persistent /data (DATA= on the kernel cmdline): Android-x86's
            // initrd mounts the DATA= device verbatim and never formats, so
            // a blank disk must be partitioned+ext4-formatted first (one-shot
            // Alpine formatter guest). Already-formatted disks are reused
            // untouched — this is the persistence path for Rank C downloads.
            let wants_data = cfg
                .append
                .as_deref()
                .map(|a| a.contains("DATA="))
                .unwrap_or(false);
            if wants_data {
                if disk_needs_format(&info.path, &disk) {
                    steps.push(format!(
                        "data disk {} has no ext4 superblock; formatting it for DATA= persistence (Alpine formatter guest)",
                        disk.display()
                    ));
                    match format_data_disk(&info.path, &cfg.accel, cfg.qmp_port, &disk) {
                        Ok(msg) => steps.push(msg),
                        Err(e) => {
                            return Err(format!(
                                "{}\nfailed to prepare blank DATA disk {}: {e}",
                                steps.join("\n"),
                                disk.display()
                            )
                            .into())
                        }
                    }
                } else {
                    steps.push(
                        "data disk already formatted; reusing for DATA= persistence".to_string(),
                    );
                }
            }
        }

        let mut child = spawn_qemu(&info.path, &cfg)?;
        // Mouse-bridge auto-spawn: the bridge is patient (adb connect +
        // guest-size retry, pump re-finds the QEMU window), so spawning it
        // here means it goes live the moment the window/guest appear —
        // no manual launch, no waiting on the supervisor.
        let adb_addr = format!("127.0.0.1:{}", cfg.adb_hostfwd_port.unwrap_or(5555));
        let bridge = if bridge_wanted(&cfg) {
            spawn_mouse_bridge(&adb_addr, &mut steps)
        } else {
            None
        };
        // Optional bidirectional serial link (socket mode): mirror to the log
        // file ourselves since QEMU isn't writing it in this mode.
        let serial_link: Option<SerialLink> = match cfg.serial_socket_port {
            Some(port) => SerialLink::connect(port, &mut child, &serial_log),
            None => None,
        };
        if cfg.serial_socket_port.is_some() && serial_link.is_none() {
            steps.push(
                "WARNING: could not connect to serial socket; serial log may be empty"
                    .to_string(),
            );
        }

        Ok(Self {
            cfg,
            child,
            bridge,
            serial_link,
            serial_diag_sent: false,
            suppress_diag_resend: false,
            last_diag_sent: None,
            diag_announced: false,
            adb: locate_adb(),
            adb_addr,
            steps,
            serial_log,
            start: Instant::now(),
            boot_completed: false,
            last_prop: String::new(),
            release: String::new(),
            model: String::new(),
        })
    }

    /// Drain the serial socket and (re)send the network/adbd setup commands
    /// when the guest console prompt is present (first time + every 60 s).
    fn pump_serial(&mut self) {
        let allow_diag = !self.suppress_diag_resend
            && self
                .last_diag_sent
                .map(|t| t.elapsed() > Duration::from_secs(60))
                .unwrap_or(true);
        if serial_housekeeping(&mut self.serial_link, &mut self.serial_diag_sent, allow_diag) {
            self.last_diag_sent = Some(Instant::now());
            if !self.diag_announced {
                self.steps.push(
                    "serial console prompt seen; typed diagnostic/adbd commands".to_string(),
                );
                self.diag_announced = true;
            }
        }
    }

    /// Poll adb for sys.boot_completed until `timeout` or QEMU exits.
    /// Android-x86 silences printk in normal mode, so adb (once the serial
    /// setup has addressed the NIC and started adbd on TCP) is the signal.
    /// The deadline is `start + timeout` (start was stamped at spawn, so
    /// the budget includes spawn/settle time already spent). Each loop
    /// pumps the serial socket (diag batch on first prompt, resent every
    /// 60 s via `pump_serial`); adb attempts begin 5 s after start.
    /// Until adbd answers a shell command they repeat every 5 s
    /// (`connect`, then `getprop`); once a `getprop` returns (even
    /// empty), adbd is answering, so polls tighten to every 2 s and
    /// skip the redundant `connect` until an answer is lost again.
    /// The cadence is measured from the end of each attempt, so a slow
    /// attempt (5 s timeouts against a still-dead guest) cannot storm.
    /// On success the release/model props are fetched in one batched
    /// shell call. Without an adb binary it only pumps serial until
    /// the deadline/exit and returns false.
    pub fn wait_boot_completed(&mut self, timeout: Duration) -> bool {
        let deadline = self.start + timeout;
        let adb_bin = self.adb.clone();
        if let Some(adb_bin) = &adb_bin {
            let mut next_attempt = self.start + Duration::from_secs(5);
            let mut adbd_answered = false;
            while Instant::now() < deadline {
                self.pump_serial();
                if let Ok(Some(status)) = self.child.try_wait() {
                    self.steps.push(format!("QEMU exited early ({status})"));
                    break;
                }
                if Instant::now() >= next_attempt {
                    if !adbd_answered {
                        let _ = adb_run(
                            adb_bin,
                            &["connect", &self.adb_addr],
                            Duration::from_secs(5),
                        );
                    }
                    let prop = adb_run(
                        adb_bin,
                        &["-s", &self.adb_addr, "shell", "getprop", "sys.boot_completed"],
                        Duration::from_secs(5),
                    );
                    // Any returned output (even empty) means adbd
                    // answered a shell command; only then is the
                    // tighter cadence (and skipping `connect`) safe.
                    adbd_answered = prop.is_some();
                    if let Some(prop) = prop {
                        self.last_prop = prop.trim().to_string();
                        if self.last_prop == "1" {
                            self.boot_completed = true;
                            let rel_model = adb_run(
                                adb_bin,
                                &[
                                    "-s",
                                    &self.adb_addr,
                                    "shell",
                                    "getprop ro.build.version.release; getprop ro.product.model",
                                ],
                                Duration::from_secs(5),
                            )
                            .unwrap_or_default();
                            let mut props = rel_model.lines().map(|l| l.trim().to_string());
                            self.release = props.next().unwrap_or_default();
                            self.model = props.next().unwrap_or_default();
                            break;
                        }
                    }
                    next_attempt = Instant::now()
                        + if adbd_answered {
                            Duration::from_secs(2)
                        } else {
                            Duration::from_secs(5)
                        };
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        } else {
            self.steps.push(
                "WARNING: adb not found; cannot poll boot_completed (install platform-tools)"
                    .to_string(),
            );
            while Instant::now() < deadline {
                self.pump_serial();
                if let Ok(Some(status)) = self.child.try_wait() {
                    self.steps.push(format!("QEMU exited early ({status})"));
                    break;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        }
        self.boot_completed
    }

    /// Sleep for `dur`, draining serial (and re-sending setup commands on the
    /// 60 s cadence) so guest networking stays repaired during long waits.
    pub fn wait_seconds(&mut self, dur: Duration) {
        let deadline = Instant::now() + dur;
        while Instant::now() < deadline {
            self.pump_serial();
            if let Ok(Some(_status)) = self.child.try_wait() {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    /// Poll until the keyguard reports unlocked (`mShowingLockscreen=
    /// false` in `dumpsys window windows`) or `budget` expires. Replaces
    /// fixed post-dismiss sleeps: the dismiss composite has usually
    /// already taken effect by the first poll, so this exits in ~1 s
    /// instead of always burning the full wait. Same-or-shorter bound
    /// as the sleeps it replaces — callers pass the old fixed duration
    /// as `budget`; a guest whose dumpsys lacks the field (or never
    /// unlocks) simply expires the budget and proceeds exactly like
    /// the old fixed wait. Each poll is a single short-timeout shell
    /// call, and the budget is re-checked between polls.
    pub fn wait_keyguard_dismissed(&mut self, budget: Duration) {
        let deadline = Instant::now() + budget;
        while Instant::now() < deadline {
            let out = self.adb_shell(
                "dumpsys window windows | grep mShowingLockscreen",
                Duration::from_secs(5),
            );
            if out
                .as_deref()
                .map(|o| o.contains("mShowingLockscreen=false"))
                .unwrap_or(false)
            {
                return;
            }
            self.wait_seconds(Duration::from_millis(500));
        }
    }

    /// Run adb without a device selector (connect/devices).
    pub fn adb_raw(&self, args: &[&str], timeout: Duration) -> Option<String> {
        self.adb
            .as_ref()
            .and_then(|bin| adb_run(bin, args, timeout))
    }

    /// Run adb scoped to this guest (`-s 127.0.0.1:<port>`).
    pub fn adb_device(&self, args: &[&str], timeout: Duration) -> Option<String> {
        let mut full: Vec<&str> = vec!["-s", &self.adb_addr];
        full.extend_from_slice(args);
        self.adb_raw(&full, timeout)
    }

    /// Run a shell command string inside the guest via adb.
    pub fn adb_shell(&self, command: &str, timeout: Duration) -> Option<String> {
        self.adb_device(&["shell", command], timeout)
    }

    /// Push the host-downloaded Houdini 9 squashfs into the guest and
    /// (re)trigger the nativebridge service. The 9.0-r2 ISO ships only a
    /// 0-byte `/system/lib/libhoudini.so` placeholder; `enable_nativebridge`
    /// loops mounting `houdini9_y.sfs` from `/data/media/0/arm/`, so dropping
    /// the real file there lets its next loop iteration (~30 s cadence)
    /// mount it into `/system/lib/arm` and bind-mount it over the
    /// placeholder. No-op (with a step note) if the local file is absent —
    /// fetch it with `python scripts/prepare-android.py`.
    pub fn push_houdini_if_present(&mut self) {
        let local = PathBuf::from("images/houdini9_y.sfs");
        if !local.exists() {
            self.steps.push(format!(
                "houdini sfs not found at {} (run: python scripts/prepare-android.py); skipping push",
                local.display()
            ));
            return;
        }
        let ready = self
            .adb_shell(
                "test -s /system/lib/libhoudini.so && echo READY",
                Duration::from_secs(10),
            )
            .map(|o| o.contains("READY"))
            .unwrap_or(false);
        if ready {
            self.steps
                .push("houdini already loaded in guest (/system/lib/libhoudini.so non-empty)".to_string());
            return;
        }
        // adbd's shell user cannot write /data/media/0/arm (0700 media_rw,
        // verified: "Permission denied"), and a failed push can wedge the
        // adb sync session (a later install-multiple then failed to write).
        // So: push to shell-writable /data/local/tmp, then move it into
        // place with the root serial shell. Reconnect first for a clean
        // transport.
        let addr = self.adb_addr.clone();
        let _ = self.adb_raw(&["connect", &addr], Duration::from_secs(10));
        let local_str = local.display().to_string();
        let out = self.adb_device(
            &["push", &local_str, "/data/local/tmp/houdini9_y.sfs"],
            Duration::from_secs(300),
        );
        let summary = out
            .as_deref()
            .map(|o| o.trim().replace('\n', " "))
            .unwrap_or_else(|| "<no output>".to_string());
        self.steps
            .push(format!("adb push houdini9_y.sfs -> /data/local/tmp: {summary}"));
        if !summary.contains("pushed") && !summary.contains("bytes") {
            self.steps.push(
                "houdini push to /data/local/tmp did not confirm; skipping placement".to_string(),
            );
            return;
        }
        // Root serial shell: place the file where enable_nativebridge's
        // mount loop looks for it, then copy as root (dir is 0700 media_rw).
        self.serial_send_line(
            "mkdir -p /data/media/0/arm; cp /data/local/tmp/houdini9_y.sfs /data/media/0/arm/houdini9_y.sfs; ls -l /data/media/0/arm/; setprop persist.sys.nativebridge 1",
        );
        self.wait_seconds(Duration::from_secs(5));
        if let Some(ls) = self.adb_shell("ls -l /data/local/tmp/houdini9_y.sfs", Duration::from_secs(15)) {
            self.steps
                .push(format!("guest staged houdini: {}", ls.trim().replace('\n', " ")));
        }
    }

    /// Wait until the serial shell is idle at a prompt (no output for
    /// ~1.5 s following a prompt) or timeout — so a one-shot line sent next
    /// isn't queued behind a multi-second diag batch still executing.
    pub fn wait_serial_idle(&mut self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        let mut last_len = 0usize;
        let mut quiet_since = Instant::now();
        loop {
            let mut idle = false;
            if let Some(link) = self.serial_link.as_mut() {
                let before = link.buf.len();
                link.drain();
                if link.buf.len() != before {
                    quiet_since = Instant::now();
                    last_len = link.buf.len();
                }
                let _ = last_len;
                let tail = link.buf.trim_end();
                idle = tail.ends_with("console:/ #") && quiet_since.elapsed() > Duration::from_millis(1500);
            }
            if idle || Instant::now() >= deadline {
                return;
            }
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Type one line into the guest root serial shell (best-effort; no-op
    /// without a serial link). Used for root-only file placement that the
    /// adb shell user cannot do.
    pub fn serial_send_line(&mut self, line: &str) {
        if let Some(link) = self.serial_link.as_mut() {
            link.drain();
            link.send_line(line);
        }
    }

    /// Screendump to `path` (PNG form). Returns a human-readable
    /// result line for the report. Best-effort, never fails the
    /// caller (every failure is a "not captured/failed: ..." string
    /// the step log records): writes the absolute form of `path`
    /// (creating parent dirs, defaulting the base to the current
    /// directory). When the run is headless-GL (see
    /// `QemuConfig::vnc_port`), captures VNC-primary over a fresh
    /// short-lived RFB connection — QMP screendump deterministically
    /// fails "no surface" there once the guest scanout is a GL
    /// texture — and falls back to the QMP path below on any VNC
    /// error. The QMP path uses a fresh connection (capabilities
    /// renegotiated), PNG preferred, PPM (`*.ppm`) if PNG fails,
    /// and reports "not captured (...)" if QEMU has exited or QMP
    /// cannot be reached. Signatures at every capture point
    /// (45s/drive/late rounds, boot/install failure frames) are
    /// unchanged.
    pub fn screendump(&mut self, path: &Path) -> String {
        if let Ok(Some(_status)) = self.child.try_wait() {
            return "not captured (QEMU not running)".to_string();
        }
        let abs = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join(path)
        };
        if let Some(parent) = abs.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut vnc_err: Option<String> = None;
        if let Some(port) = self.cfg.vnc_screendump_port() {
            match crate::vnc_client::capture_png(port) {
                Ok(png) => match std::fs::write(&abs, &png) {
                    Ok(()) => {
                        return format!("{} ({} bytes, VNC)", abs.display(), size_of(&abs));
                    }
                    Err(e) => vnc_err = Some(format!("write {}: {e}", abs.display())),
                },
                Err(e) => vnc_err = Some(e),
            }
        }
        let vnc_note = |vnc_err: &Option<String>| -> String {
            match vnc_err {
                Some(e) => format!("; VNC also failed: {e}"),
                None => String::new(),
            }
        };
        let Ok(mut qmp) = QmpClient::connect(self.cfg.qmp_port, &mut self.child) else {
            return format!("not captured (QMP connect failed){}", vnc_note(&vnc_err));
        };
        let _ = qmp.execute("qmp_capabilities");
        match qmp.execute_with_args(
            "screendump",
            serde_json::json!({"filename": abs.display().to_string(), "format": "png"}),
        ) {
            Ok(_) => format!("{} ({} bytes)", abs.display(), size_of(&abs)),
            Err(e) => {
                let ppm = abs.with_extension("ppm");
                match qmp.execute_with_args(
                    "screendump",
                    serde_json::json!({"filename": ppm.display().to_string(), "format": "ppm"}),
                ) {
                    Ok(_) => format!("{} ({} bytes, PPM)", ppm.display(), size_of(&ppm)),
                    Err(e2) => format!("failed: {e} / {e2}{}", vnc_note(&vnc_err)),
                }
            }
        }
    }

    /// Capture an internal VM snapshot (`savevm <tag>` via HMP over QMP):
    /// RAM+device+disk state, restore later with -loadvm. HMP is used
    /// because proper QMP snapshot-save is an async job needing blockdev
    /// node names (our -drive sets none) — acceptable for a prototype.
    /// savevm pauses the guest while writing state (seconds to tens of
    /// seconds for multi-GiB touched RAM), hence the long read timeout.
    /// Returns a human-readable result line for the report. Restore
    /// semantics: the tag restores only with the capture run's
    /// accel/cpu/smp/memory/machine tuple, and the disk reverts to the
    /// snapshot point (later installs/downloads are discarded).
    pub fn save_snapshot(&mut self, tag: &str) -> String {
        if let Ok(Some(_status)) = self.child.try_wait() {
            return "not saved (QEMU not running)".to_string();
        }
        let Ok(mut qmp) = QmpClient::connect(self.cfg.qmp_port, &mut self.child) else {
            return "not saved (QMP connect failed)".to_string();
        };
        let _ = qmp.execute("qmp_capabilities");
        qmp.set_read_timeout(Duration::from_secs(300));
        match qmp.execute_with_args(
            "human-monitor-command",
            serde_json::json!({"command-line": format!("savevm {tag}")}),
        ) {
            // HMP errors come back inside an Ok result string (e.g.
            // WHPX blocks savevm: "Error: State blocked due to missing
            // dirty memory tracking support...") — a bare Ok is NOT
            // proof a snapshot exists. Treat an error-looking result
            // as failure so callers never trust a phantom snapshot.
            Ok(ret) if ret.to_string().to_lowercase().contains("error") => {
                format!("not saved (savevm '{tag}' HMP error: {ret})")
            }
            Ok(ret) => format!("saved snapshot '{tag}' (QMP returned {ret})"),
            Err(e) => format!("savevm '{tag}' failed: {e}"),
        }
    }

    /// If --snapshot-after-boot was configured, let the just-booted guest
    /// settle briefly (boot anim/PackageManager churn) and capture the
    /// snapshot. No-op otherwise. Callers gate on boot success. The
    /// captured tag restores via `-loadvm` only with the same
    /// accel/cpu/smp/memory/machine as this run, and restoring reverts
    /// the disk to this settled post-boot point.
    pub fn maybe_save_snapshot_after_boot(&mut self) {
        let Some(tag) = self.cfg.snapshot_after_boot.clone() else {
            return;
        };
        self.wait_seconds(Duration::from_secs(20));
        let msg = self.save_snapshot(&tag);
        self.steps.push(format!("snapshot-after-boot '{tag}': {msg}"));
    }

    /// If --snapshot-before-shutdown was configured, capture the snapshot
    /// directly (no settle wait; this is an end-of-run checkpoint, e.g.
    /// post-download state). Restoring this tag reverts the disk to the
    /// checkpoint; accel/cpu/smp/memory/machine must match the capture
    /// run. No-op otherwise.
    pub fn maybe_save_snapshot_before_shutdown(&mut self) {
        let Some(tag) = self.cfg.snapshot_before_shutdown.clone() else {
            return;
        };
        let msg = self.save_snapshot(&tag);
        self.steps.push(format!("snapshot-before-shutdown '{tag}': {msg}"));
    }

    /// Graceful-ish shutdown: 1 s grace for an already-exited guest,
    /// then ACPI powerdown over a fresh QMP connection (wait 10 s), then
    /// QMP `quit` via `try_qmp_quit` (wait 5 s), then kill + reap.
    /// Returns the exit status if the process was observed exiting
    /// during those waits, else `None` (a step note records the kill).
    pub fn shutdown(&mut self) -> Option<std::process::ExitStatus> {
        // Stop the bridge before the guest starts going away: no gestures
        // in flight against a shutting-down guest; the next launch
        // auto-spawns its own bridge.
        if let Some(mut bridge) = self.bridge.take() {
            let _ = bridge.kill();
            let _ = bridge.wait();
        }
        let mut exited = wait_for_exit(&mut self.child, Duration::from_secs(1));
        if exited.is_none() {
            if let Ok(mut qmp) = QmpClient::connect(self.cfg.qmp_port, &mut self.child) {
                let _ = qmp.execute("qmp_capabilities");
                let _ = qmp.execute("system_powerdown");
            }
            exited = wait_for_exit(&mut self.child, Duration::from_secs(10));
        }
        if exited.is_none() {
            let cfg = self.cfg.clone();
            let _ = try_qmp_quit(&cfg, &mut self.child);
            exited = wait_for_exit(&mut self.child, Duration::from_secs(5));
        }
        if exited.is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.steps
                .push("killed QEMU (no clean shutdown)".to_string());
        }
        exited
    }

    /// Final serial drain, then the whole serial log as text.
    pub fn serial_log_text(&mut self) -> String {
        for _ in 0..3 {
            if let Some(link) = self.serial_link.as_mut() {
                link.drain();
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        read_log(&self.serial_log)
    }
}

/// Whether a run should auto-spawn the mouse bridge (see
/// `QemuConfig::bridge`): `Some(true)`/`Some(false)` win; `None`
/// (default) is auto — on for windowed (`!headless`), off headless.
fn bridge_wanted(cfg: &QemuConfig) -> bool {
    match cfg.bridge {
        Some(true) => true,
        Some(false) => false,
        None => !cfg.headless,
    }
}

/// Spawn the guest touch-gesture bridge (`scripts/mouse-bridge.ps1`)
/// alongside QEMU for interactive runs. The bridge is patient by design
/// (it retries `adb connect` + the guest-size query for up to 300 s and
/// its pump re-finds the QEMU window), so spawning it here — right
/// after QEMU — means it goes live the moment the window and guest
/// appear, with no manual launch. Returns `None` (with a step note)
/// when the script is missing or the spawn fails; the VM itself is
/// never affected. The child is killed by `AndroidSession::shutdown`.
fn spawn_mouse_bridge(adb_serial: &str, steps: &mut Vec<String>) -> Option<Child> {
    let script = PathBuf::from("scripts/mouse-bridge.ps1");
    if !script.exists() {
        steps.push(
            "mouse-bridge: scripts/mouse-bridge.ps1 not found; skipped \
             (run from the repo root)"
                .to_string(),
        );
        return None;
    }
    let log_path = PathBuf::from("target/mouse-bridge.log");
    if let Some(parent) = log_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let file = match std::fs::File::create(&log_path) {
        Ok(f) => f,
        Err(e) => {
            steps.push(format!(
                "WARNING: mouse-bridge log {} not creatable ({e}); bridge not started",
                log_path.display()
            ));
            return None;
        }
    };
    // Both streams share one file: try_clone dups the handle (independent
    // offsets). The bridge's progress goes to stdout (Write-Host); stderr
    // only carries fatal Write-Error output, so offset collisions are
    // negligible.
    let err_file = file.try_clone().ok();
    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .args(["-AdbSerial", adb_serial])
        .stdout(std::process::Stdio::from(file))
        .stderr(match err_file {
            Some(f) => std::process::Stdio::from(f),
            None => std::process::Stdio::null(),
        });
    apply_no_window(&mut cmd);
    match cmd.spawn() {
        Ok(child) => {
            steps.push(format!(
                "mouse-bridge: auto-started (pid {}, log {}; --no-bridge disables)",
                child.id(),
                log_path.display()
            ));
            Some(child)
        }
        Err(e) => {
            steps.push(format!("WARNING: mouse-bridge spawn failed: {e}"));
            None
        }
    }
}

/// Phase 2b: boot the Android-x86 live image headlessly (direct -kernel
/// boot; ISO attached as CD-ROM for system.sfs; blank IDE disk created on
/// first run) and verify Android reached userspace by polling adb for
/// `sys.boot_completed=1` over the user-net hostfwd. A QMP screendump is
/// captured before shutdown either way. PASS (Ok) iff boot_completed==1;
/// otherwise the error carries the classification evidence (serial
/// highlights, screendump path, adb output). The snapshot hooks fire
/// only on boot success: `--snapshot-after-boot` right after the boot
/// wait (with its settle delay) and `--snapshot-before-shutdown` just
/// before shutdown; on success the `/data` mount is also recorded as
/// persistence evidence.
pub fn run_android_boot(
    cfg: &QemuConfig,
    timeout: Duration,
    screendump: &Path,
) -> Result<String, Box<dyn std::error::Error>> {
    let mut session = AndroidSession::spawn(cfg)?;
    session.wait_boot_completed(timeout);
    let elapsed = session.start.elapsed().as_secs();
    if session.boot_completed {
        session.maybe_save_snapshot_after_boot();
    }

    if session.serial_diag_sent {
        session.steps.push(
            "serial diagnostics were sent to the guest console shell (see serial log)"
                .to_string(),
        );
    }
    let screendump_info = session.screendump(screendump);
    // /data backing evidence: a non-tmpfs mount proves the DATA= disk mounted.
    if session.boot_completed {
        if let Some(df) = session.adb_shell("df -h /data; mount | grep -E ' /data '", Duration::from_secs(15)) {
            let flat = df.trim().replace('\n', " ");
            if !flat.is_empty() {
                session.steps.push(format!("/data mount: {flat}"));
            }
        }
    }
    let adb_devices = session
        .adb_raw(&["devices"], Duration::from_secs(5))
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if session.boot_completed {
        session.maybe_save_snapshot_before_shutdown();
    }
    let exited = session.shutdown();
    let log = session.serial_log_text();

    let mut steps = session.steps.clone();
    steps.push(format!(
        "waited {elapsed}s; sys.boot_completed='{}'{}",
        session.last_prop,
        if session.release.is_empty() {
            String::new()
        } else {
            format!(" (Android {}, {})", session.release, session.model)
        }
    ));
    steps.push(format!("screendump: {screendump_info}"));
    if !adb_devices.is_empty() {
        steps.push(format!("adb devices:\n{adb_devices}"));
    }
    steps.push(format!(
        "serial log: {} ({} lines)",
        session.serial_log.display(),
        log.lines().count()
    ));
    let highlights = boot_highlights(&log);
    if !highlights.is_empty() {
        steps.push(format!(
            "serial highlights (last {}):\n{}",
            highlights.len(),
            highlights.join("\n")
        ));
    }
    let tail = log_tail(&log, 10);
    if !tail.is_empty() {
        steps.push(format!("serial tail:\n{tail}"));
    }
    match exited {
        Some(status) => steps.push(format!("QEMU exited ({status})")),
        None => steps.push("QEMU did not exit".to_string()),
    }

    if session.boot_completed {
        steps.push(
            "boot-android OK: Android booted (sys.boot_completed=1 over adb); Rank S reached"
                .to_string(),
        );
        Ok(steps.join("\n"))
    } else {
        Err(format!(
            "{}\nboot-android NOT COMPLETE: sys.boot_completed never became 1 within {}s (last='{}'). \
             See screendump/serial log above to classify (graphics? Ethernet/adbd? init failure?)",
            steps.join("\n"),
            timeout.as_secs(),
            session.last_prop
        )
        .into())
    }
}

/// Logcat lines worth surfacing for crash/launch classification.
fn logcat_highlights(log: &str) -> Vec<String> {
    const NEEDLES: &[&str] = &[
        "Unity",
        "aniplex",
        "Fate",
        "GRAND ORDER",
        "AndroidRuntime",
        "FATAL EXCEPTION",
        "libnb",
        "native.bridge",
        "native_bridge",
        "EGL",
        "GLES",
        "CRASH",
        "tombstone",
        "lowmemorykiller",
        "ANR",
        "Choreographer",
        "NumberFormatException",
        "pending exception",
        "artd",
        "installd",
        "PackageManager",
    ];
    let hits: Vec<String> = log
        .lines()
        .filter(|l| NEEDLES.iter().any(|n| l.contains(n)))
        .map(|l| format!("  | {l}"))
        .collect();
    let start = hits.len().saturating_sub(60);
    hits[start..].to_vec()
}

/// True iff `logcat` contains a hard-fatal signature tied to game death:
/// a libc `Fatal signal` line, a `Cannot process signal 4` (SIGILL, e.g.
/// Bliss16 at ConvertF16F32), a `malloc(...) failed` line (Bliss15
/// title-load bad_alloc), `bad_alloc`, or a `tombstone` marker. Needles
/// match the spellings already used by the end-of-run classification
/// (`tombstone` in `logcat_highlights`; signal/`UnityMain` lines in
/// `run_fgo_test`). Deliberately narrow: a bare `signal` substring or a
/// `failed` without `malloc(` does not count.
fn has_fatal_game_signature(logcat: &str) -> bool {
    logcat.contains("Fatal signal")
        || logcat.contains("Cannot process signal 4")
        || logcat.contains("bad_alloc")
        || logcat.contains("tombstone")
        || logcat
            .lines()
            .any(|l| l.contains("malloc(") && l.contains("failed"))
}

/// True iff the poll output lists a tombstone *filename* that was not
/// in the pre-launch baseline listing. Filename-only lines (no
/// whitespace) from the guest `ls | grep tombstone` are compared by
/// exact name; logcat lines merely mentioning tombstone contain spaces
/// and never count here (they feed `has_fatal_game_signature` instead).
fn has_new_tombstone(poll_out: &str, baseline: &str) -> bool {
    let known: Vec<&str> = baseline
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect();
    poll_out.lines().any(|l| {
        let t = l.trim();
        t.starts_with("tombstone")
            && !t.contains(|c: char| c.is_whitespace())
            && !known.contains(&t)
    })
}

/// Poll the guest once for a fatal game-death signature: pidof (context
/// only — an empty pid alone never triggers, since pids change across
/// restarts/transitions), a tombstone listing diffed against the
/// pre-launch baseline (a stale tombstone from a previous crashed run
/// on this persistent disk is in the baseline and must not trigger),
/// and a bounded logcat grep run guest-side (toybox grep) so output
/// stays tiny; the host re-checks the filtered output (filename-only
/// tombstone lines removed) with `has_fatal_game_signature`.
/// adb None/timeout reads as no-signal (false).
fn fatal_game_signature_present(s: &AndroidSession, tombstone_baseline: &str) -> bool {
    let out = s.adb_shell(
        "pidof com.aniplex.fategrandorder; test -s /storage/emulated/0/Android/data/com.aniplex.fategrandorder/files/tombstone_00 && echo TOMB; ls /storage/emulated/0/Android/data/com.aniplex.fategrandorder/files/ 2>/dev/null | grep tombstone; logcat -d -t 200 | grep -E 'Fatal signal|Cannot process signal|bad_alloc|malloc.*failed|tombstone'",
        Duration::from_secs(15),
    );
    match out {
        Some(out) => {
            let filtered: String = out
                .lines()
                .filter(|l| {
                    let t = l.trim();
                    !(t.starts_with("tombstone")
                        && !t.contains(|c: char| c.is_whitespace()))
                })
                .collect::<Vec<_>>()
                .join("\n");
            has_new_tombstone(&out, tombstone_baseline)
                || has_fatal_game_signature(&filtered)
        }
        None => false,
    }
}

/// Consecutive drive/late presence polls that must show the game gone
/// (see `GamePresenceTracker`) before the remaining rounds are skipped.
/// At the drive/late cadence (post-tap waits of 20-30 s / 50+5 s plus
/// per-round screendump/smaps/poll overhead) three polls span roughly
/// 46-76 s of grace in the drive loop and 116-130 s in the late loop
/// between the first and third missed poll, so a transient process
/// restart that restores foreground within that window resets the
/// count instead of triggering.
const GAME_GONE_CONSECUTIVE_POLLS: u32 = 3;

/// One drive/late presence observation, parsed host-side from the
/// marked sections of `poll_game_presence`'s batched shell: every pid
/// `pidof` returned, whether any focus/resumed-activity line named the
/// game package, and whether `/proc/<tracked main pid>` still existed
/// (`Some(true)`/`Some(false)`; `None` when no main pid was tracked at
/// poll time or the proc section carried neither marker). `unknown`
/// (adb timeout/failure, or a reply without the section markers) means
/// no evidence either way: the tracker holds its state untouched.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PresenceObs {
    unknown: bool,
    foreground_fgo: bool,
    pids: Vec<u32>,
    tracked_main_alive: Option<bool>,
}

impl PresenceObs {
    fn unknown() -> Self {
        Self {
            unknown: true,
            foreground_fgo: false,
            pids: Vec::new(),
            tracked_main_alive: None,
        }
    }
}

/// Pure parse of one `poll_game_presence` reply. A reply missing the
/// ZS-PID-BEGIN marker is `unknown` (shell failure text); a reply with
/// markers but empty sections is genuine no-pid/no-focus evidence.
fn parse_presence_poll(out: &str) -> PresenceObs {
    let mut pid_text = String::new();
    let mut fg_text = String::new();
    let mut proc_text = String::new();
    // 0 = preamble (dropped), 1 = pidof, 2 = foreground, 3 = /proc test.
    let mut section = 0;
    let mut saw_marker = false;
    for line in out.lines() {
        match line.trim() {
            "ZS-PID-BEGIN" => {
                section = 1;
                saw_marker = true;
            }
            "ZS-FG-BEGIN" => section = 2,
            "ZS-PROC-BEGIN" => section = 3,
            _ => {
                let buf = match section {
                    1 => &mut pid_text,
                    2 => &mut fg_text,
                    3 => &mut proc_text,
                    _ => continue,
                };
                buf.push_str(line);
                buf.push('\n');
            }
        }
    }
    if !saw_marker {
        return PresenceObs::unknown();
    }
    PresenceObs {
        unknown: false,
        foreground_fgo: fg_text.contains("com.aniplex.fategrandorder"),
        pids: pid_text
            .split_whitespace()
            .filter_map(|t| t.parse().ok())
            .collect(),
        tracked_main_alive: if proc_text.lines().any(|l| l.trim() == "ALIVE") {
            Some(true)
        } else if proc_text.lines().any(|l| l.trim() == "GONE") {
            Some(false)
        } else {
            None
        },
    }
}

/// Poll the guest once for game-process presence: pidof (all pids, not
/// just the first token `capture_smaps` keeps), the focus/resumed
/// lines, and - when a main pid is already tracked - an existence test
/// on `/proc/<tracked>`. One batched shell at a 15 s timeout; adb
/// None/timeout reads as an `unknown` observation (never evidence of
/// death). The tracked pid is a host-held `u32`, so interpolating it
/// into the shell is safe.
fn poll_game_presence(s: &AndroidSession, tracked_main: Option<u32>) -> PresenceObs {
    let proc_test = match tracked_main {
        Some(pid) => format!("; test -d /proc/{pid} && echo ALIVE || echo GONE"),
        None => String::new(),
    };
    let out = s.adb_shell(
        &format!(
            "echo ZS-PID-BEGIN; pidof com.aniplex.fategrandorder; echo ZS-FG-BEGIN; dumpsys window windows 2>/dev/null | grep -iE 'mCurrentFocus|mFocusedApp'; dumpsys activity activities 2>/dev/null | grep -iE 'mResumedActivity|topResumedActivity' | head -3; echo ZS-PROC-BEGIN{proc_test}"
        ),
        Duration::from_secs(15),
    );
    match out {
        Some(out) => parse_presence_poll(&out),
        None => PresenceObs::unknown(),
    }
}

/// Phase-aware gone-game tracker for the drive/late loops: a pure
/// state machine over `PresenceObs` polls (unit-tested below). It
/// remembers whether FGO was ever seen in the foreground and the main
/// pid adopted at the first foreground observation (first pidof
/// token). A poll counts as missing only when the foreground is not
/// FGO *and* the tracked main pid is gone (absent from pidof or
/// `/proc/<main>` gone - a surviving service pid alone, the R5/R6
/// respawn pattern, therefore still counts as missing; with no main
/// pid adopted yet, only a fully empty pidof counts). Three
/// consecutive missing polls after a foreground sighting trigger the
/// early exit (covers tombstone-less self-SIGKILL, e.g. the VirGL
/// hang death, which `fatal_game_signature_present` cannot see).
/// Deliberate non-goals: a hung-but-alive process (main pid present,
/// foreground still FGO) never counts as missing.
#[derive(Debug, Clone, PartialEq, Eq)]
struct GamePresenceTracker {
    seen_foreground_fgo: bool,
    main_pid: Option<u32>,
    missing_polls: u32,
}

impl GamePresenceTracker {
    fn new(seen_foreground_fgo: bool) -> Self {
        Self {
            seen_foreground_fgo,
            main_pid: None,
            missing_polls: 0,
        }
    }

    /// Feed one poll; returns true once the game is gone for
    /// `GAME_GONE_CONSECUTIVE_POLLS` consecutive polls after having
    /// been seen in the foreground. Unknown polls hold all state.
    fn observe(&mut self, obs: &PresenceObs) -> bool {
        if obs.unknown {
            return false;
        }
        if obs.foreground_fgo {
            self.seen_foreground_fgo = true;
            // Adopt the main pid (first pidof token) at a foreground
            // observation; on a restart-under-foreground (tracked pid
            // gone, a different first token present) re-adopt the
            // replacement instead of tracking the dead pid forever.
            if let Some(first) = obs.pids.first().copied() {
                let adopt = match self.main_pid {
                    None => true,
                    Some(m) => m != first && obs.tracked_main_alive == Some(false),
                };
                if adopt {
                    self.main_pid = Some(first);
                }
            }
            // Foreground FGO is strong alive evidence: reset. (A
            // foreground sighting with an empty pidof is contradictory
            // guest state; the next poll's foreground flip, if any,
            // starts counting from here.)
            self.missing_polls = 0;
            return false;
        }
        if !self.seen_foreground_fgo {
            // Launch transition / never-foreground: pidof-empty here
            // is the deliberate false positive the hard-fatal poll
            // already ignores, so never count it.
            self.missing_polls = 0;
            return false;
        }
        let main_missing = match self.main_pid {
            Some(m) => !obs.pids.contains(&m) || obs.tracked_main_alive == Some(false),
            None => obs.pids.is_empty(),
        };
        if main_missing {
            self.missing_polls += 1;
        } else {
            self.missing_polls = 0;
        }
        self.missing_polls >= GAME_GONE_CONSECUTIVE_POLLS
    }
}

/// Capture /proc/<pid> memory evidence (status Vm* lines + smaps_rollup +
/// full maps) via adb into fgo-smaps-<label>.txt / fgo-maps-<label>.txt next
/// to the screendumps; returns a one-line summary for the step log.
/// Best-effort: permission denials are recorded in the files, not fatal.
/// Needs adb root (or permissive SELinux) for other-uid processes.
/// One batched shell (pidof + status + rollup + full maps, split host-side
/// on the ZS-*-BEGIN markers) at the old maps-sized 30 s timeout replaces
/// four sequential shells; a failed shell writes neither file.
fn capture_smaps(s: &AndroidSession, dir: &Path, label: &str) -> String {
    let out = s.adb_shell(
        "p=$(pidof com.aniplex.fategrandorder); p=${p%% *}; echo ZS-PID-BEGIN; echo $p; echo ZS-STATUS-BEGIN; grep -E 'VmSize|VmRSS|VmData|VmStk|Threads' /proc/$p/status 2>&1; echo ZS-SMAPS-BEGIN; head -20 /proc/$p/smaps_rollup 2>&1; echo ZS-MAPS-BEGIN; cat /proc/$p/maps 2>&1",
        Duration::from_secs(30),
    );
    let Some(out) = out else {
        return format!("smaps[{label}]: capture failed");
    };
    // Whole-line markers only: a maps/status/rollup line starts with a hex
    // address range or a `Key:` field, so it can never equal a marker.
    let mut pid_text = String::new();
    let mut status = String::new();
    let mut rollup = String::new();
    let mut maps = String::new();
    // 0 = preamble (dropped), 1 = pid, 2 = status, 3 = rollup, 4 = maps.
    let mut section = 0;
    for line in out.lines() {
        match line.trim() {
            "ZS-PID-BEGIN" => section = 1,
            "ZS-STATUS-BEGIN" => section = 2,
            "ZS-SMAPS-BEGIN" => section = 3,
            "ZS-MAPS-BEGIN" => section = 4,
            _ => {
                let buf = match section {
                    1 => &mut pid_text,
                    2 => &mut status,
                    3 => &mut rollup,
                    4 => &mut maps,
                    _ => continue,
                };
                buf.push_str(line);
                buf.push('\n');
            }
        }
    }
    let pid = pid_text.split_whitespace().next().unwrap_or("").to_string();
    if pid.is_empty() {
        return format!("smaps[{label}]: no game pid");
    }
    let _ = std::fs::write(
        dir.join(format!("fgo-smaps-{label}.txt")),
        format!("{status}\n{rollup}"),
    );
    let _ = std::fs::write(dir.join(format!("fgo-maps-{label}.txt")), &maps);
    format!(
        "smaps[{label}] pid={pid}: {}",
        status.trim().replace('\n', " ")
    )
}

/// True when `--no-drive-taps` hands input entirely to the human: the
/// single predicate gating toast/drive/late taps + serial diagnostics.
fn should_skip_drive_taps(cfg: &QemuConfig) -> bool {
    cfg.no_drive_taps
}

/// Sentinel-file stop check for `--hold-open`: true iff the file exists.
/// Filesystem-only so the park loop stays unit-testable (no QEMU/stdin).
fn hold_open_stop_requested(stop_path: &Path) -> bool {
    stop_path.exists()
}

/// `--hold-open` park cadence (presence polls run every 6th pass).
const HOLD_OPEN_POLL: Duration = Duration::from_secs(5);

/// `--hold-open` parking (see `QemuConfig::hold_open`): hold the guest
/// open after pre-park evidence instead of shutting QEMU down, until a
/// stop signal checked every `HOLD_OPEN_POLL`: a `STOP` file in the
/// screendump dir (printed live — steps otherwise surface only when
/// `run_fgo_test` returns), a stdin `quit` line (reader thread+channel;
/// EOF disables that signal), or QEMU exiting on its own (poweroff or
/// external QMP `quit`, via `try_wait`). Fresh QMP `query-status` per
/// pass lets external clients connect between passes. A gone game is
/// logged once and parking continues (user may relaunch in-guest); the
/// caller then runs snapshot-before-shutdown + shutdown + verdict on
/// the pre-park evidence (park play is not reclassified). No signal
/// handling (std has none without a crate): Ctrl+C would orphan QEMU.
fn park_hold_open(
    s: &mut AndroidSession,
    screendump_dir: &Path,
    presence: &mut GamePresenceTracker,
) {
    let stop_path = screendump_dir.join("STOP");
    // A stale STOP from an earlier run must not end this hold instantly.
    let _ = std::fs::remove_file(&stop_path);
    let entry = format!(
        "hold-open: parking with QEMU open; touch {} or type 'quit' on stdin to stop (do not use Ctrl+C — it would orphan QEMU)",
        stop_path.display()
    );
    eprintln!("{entry}");
    s.steps.push(entry);
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            match line {
                Ok(l) if l.trim().eq_ignore_ascii_case("quit") => {
                    let _ = tx.send(());
                    break;
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    });
    let mut last_status = String::new();
    let mut gone_logged = false;
    let mut qmp_failure_logged = false;
    let mut stdin_closed_logged = false;
    let mut pass = 0u64;
    let reason: String = loop {
        pass += 1;
        if let Ok(Some(status)) = s.child.try_wait() {
            break format!("QEMU exited while parked ({status})");
        }
        if hold_open_stop_requested(&stop_path) {
            break "STOP file appeared".to_string();
        }
        match rx.try_recv() {
            Ok(()) => break "stdin 'quit' received".to_string(),
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                if !stdin_closed_logged {
                    stdin_closed_logged = true;
                    s.steps
                        .push("hold-open: stdin closed (EOF); relying on STOP file".to_string());
                }
            }
        }
        match QmpClient::connect(s.cfg.qmp_port, &mut s.child) {
            Ok(mut q) => {
                let _ = q.execute("qmp_capabilities");
                if let Ok(status) = q.execute("query-status") {
                    let text = status.to_string();
                    if text != last_status {
                        last_status = text.clone();
                        s.steps.push(format!("hold-open: QMP query-status: {text}"));
                    }
                }
            }
            Err(_) if !qmp_failure_logged => {
                qmp_failure_logged = true;
                s.steps.push(
                    "hold-open: QMP unavailable; parking on STOP/stdin/child-exit only".to_string(),
                );
            }
            Err(_) => {}
        }
        if pass % 6 == 0 {
            let obs = poll_game_presence(s, presence.main_pid);
            let gone = presence.observe(&obs);
            if gone && !gone_logged {
                gone_logged = true;
                let note = format!(
                    "hold-open: game process gone while parked (main pid {:?} missing {} polls); staying parked — relaunch FGO in the guest or STOP to shut down",
                    presence.main_pid, presence.missing_polls
                );
                eprintln!("{note}");
                s.steps.push(note);
            } else if obs.foreground_fgo && gone_logged {
                gone_logged = false;
                s.steps
                    .push("hold-open: FGO foreground again while parked".to_string());
            }
        }
        s.wait_seconds(HOLD_OPEN_POLL);
    };
    let _ = std::fs::remove_file(&stop_path);
    let exit_note = format!("hold-open: stop signal: {reason}; resuming shutdown");
    eprintln!("{exit_note}");
    s.steps.push(exit_note);
}

/// Phase 4 discrimination test: boot Android (live image), install the given
/// APK splits with `adb install-multiple`, launch FGO via monkey, drive
/// the opening screens with taps + screendumps (plus `late_rounds` late
/// observation rounds of wait/tap/screendump/smaps), and classify the
/// result from foreground-activity dumps, screendumps, and logcat:
/// install failure, boot failure (aborts before install), not launched,
/// launched-but-init/render failure (all `Err`), or launched cleanly
/// (`Ok`, Rank A). The full logcat dump is saved next to the screendumps
/// as `fgo-logcat.txt`. Root-serial diagnostics (pc-dump, stall
/// snapshots, strace) run only when the serial diag batch was sent
/// (`AndroidSession` serial shell present; see module docs).
/// `cfg.skip_install` resumes a `--loadvm` snapshot in which FGO is
/// already installed/running: install-multiple, the Houdini push/wait,
/// the snapshot-after-boot capture, and the monkey launch are skipped
/// so the restored process (e.g. mid-download) is shepherded rather
/// than killed; its logcat is preserved to `fgo-logcat-restored.txt`
/// before the usual enlarge+clear scopes classification to the
/// resumed epoch. `cfg.no_reinstall` is the narrower fast path: the
/// operator asserts the persistent disk already has the splits, so
/// only `install-multiple` is skipped (the `pm path`/version verify,
/// Houdini push, bridge wait, logcat setup, and monkey launch still
/// run); it does not imply a snapshot resume, and `--skip-install`
/// dominates when both are set. `cfg.setprops` are applied in one
/// batched `adb shell` call after the bridge wait and immediately
/// before launch (late-bound props only; see the field docs), and
/// `cfg.launch_unity_extra`, when set and not resuming, replaces
/// the monkey launch with an `am start -e unity` launch.
/// `cfg.no_drive_taps` skips post-launch taps + serial diagnostics;
/// `cfg.hold_open` parks in `park_hold_open` after classification.
pub fn run_fgo_test(
    cfg: &QemuConfig,
    boot_timeout: Duration,
    apk_paths: &[PathBuf],
    screendump_dir: &Path,
    late_rounds: u32,
) -> Result<String, Box<dyn std::error::Error>> {
    if cfg.skip_install && cfg.loadvm.is_none() {
        return Err(
            "--skip-install requires --loadvm TAG: resume mode shepherds an \
             already-running game restored from a snapshot (without a restore \
             the package may not be installed and nothing is running)"
                .into(),
        );
    }
    if !cfg.skip_install && !cfg.no_reinstall && apk_paths.is_empty() {
        return Err("fgo-test requires at least one APK path".into());
    }
    if !cfg.skip_install && !cfg.no_reinstall {
        for p in apk_paths {
            if !p.exists() {
                return Err(format!(
                    "APK not found: {} (extract the .xapk splits into a directory first)",
                    p.display()
                )
                .into());
            }
        }
    }
    std::fs::create_dir_all(screendump_dir)?;

    let mut s = AndroidSession::spawn(cfg)?;
    s.wait_boot_completed(boot_timeout);
    if !s.boot_completed {
        let sd = s.screendump(&screendump_dir.join("fgo-boot-fail.png"));
        s.steps.push(format!("screendump: {sd}"));
        let _ = s.shutdown();
        let _ = s.serial_log_text();
        return Err(format!(
            "{}\nfgo-test ABORTED: Android did not reach sys.boot_completed=1 (last='{}')",
            s.steps.join("\n"),
            s.last_prop
        )
        .into());
    }
    if s.serial_diag_sent {
        s.steps.push(
            "serial diagnostics were sent to the guest console shell (see serial log)"
                .to_string(),
        );
    }
    // Dismiss the keyguard (Bliss/Android 12 boots to a lock screen; Android-x86
    // 9 does not). Best-effort via adb: wm dismiss-keyguard + MENU unlock key
    // + swipe up (needed on Bliss 16 restored from snapshot, where the
    // dismiss/keyevent alone did not unlock; 1024x768 display).
    // Repeated right before launch below (the lock re-engages on timeout).
    let _ = s.adb_shell(
        "wm dismiss-keyguard; input keyevent 82; svc power stayon true; input swipe 512 720 512 250 400",
        Duration::from_secs(15),
    );
    s.wait_keyguard_dismissed(Duration::from_secs(3));
    // Try adb root (userdebug guests): root adb enables /proc/<pid>/maps and
    // smaps capture for the memory-exhaustion analysis. Best-effort:
    // production adbd refuses and stays shell-scoped; reconnect either way
    // (adb root restarts adbd). Poll for adbd answering again (the actual
    // precondition) within the old fixed 3 s wait's budget instead of
    // sleeping blind: a refused root answers on the first poll, an
    // accepted one as soon as adbd has restarted. If nothing answers in
    // the budget, fall back to the old one-shot connect + id attempt.
    let _ = s.adb_raw(&["root"], Duration::from_secs(15));
    let root_deadline = Instant::now() + Duration::from_secs(3);
    let mut uid_out: Option<String> = None;
    while Instant::now() < root_deadline {
        let _ = s.adb_raw(&["connect", &s.adb_addr], Duration::from_secs(2));
        if let Some(u) = s.adb_shell("id -u", Duration::from_secs(2)) {
            uid_out = Some(u);
            break;
        }
        s.wait_seconds(Duration::from_millis(500));
    }
    if uid_out.is_none() {
        let _ = s.adb_raw(&["connect", &s.adb_addr], Duration::from_secs(10));
        uid_out = s.adb_shell("id -u", Duration::from_secs(10));
    }
    if let Some(u) = uid_out {
        s.steps.push(format!("adb uid after root attempt: {}", u.trim()));
    }
    // Optional snapshot point: booted + settled, before install. Restoring
    // later reverts the disk to here, so installs/downloads are redone —
    // that trade (reinstall cost vs saved boot) is what the prototype
    // measures. In --skip-install resume mode this capture is skipped:
    // re-saving ~20 s after restore would replace the checkpoint being
    // resumed from (same tag) or pin a later restore to this early-resume
    // point (new tag), discarding the resumed run's later progress.
    if cfg.skip_install {
        if cfg.snapshot_after_boot.is_some() {
            s.steps.push(
                "--skip-install set: skipping snapshot-after-boot capture (would re-capture the restored session)"
                    .to_string(),
            );
        }
    } else {
        s.maybe_save_snapshot_after_boot();
    }

    // --- Houdini translator (must be in place before ARM .so loads) -------
    // Push while the install below runs; the guest nativebridge service
    // picks the file up on its mount loop within ~30 s. In --skip-install
    // resume mode the restored session already has its bridge loaded.
    if cfg.skip_install {
        s.steps.push(
            "--skip-install set: skipping Houdini sfs push (restored session)".to_string(),
        );
    } else {
        s.push_houdini_if_present();
    }

    // Guest audio state (post-boot, via adb): evidence for whether
    // AudioManager's PROPERTY_OUTPUT_SAMPLE_RATE is populated — null there
    // crashed FGO's CRIWARE audio init in the previous run.
    if let Some(out) = s.adb_shell(
        "dumpsys audio | grep -iE 'sample|rate' | head -15; getprop | grep -iE '^\\[ro\\.config\\.media|audio' | head -10",
        Duration::from_secs(20),
    ) {
        let flat = out.trim().replace('\n', " ");
        if !flat.is_empty() {
            s.steps.push(format!("guest audio: {flat}"));
        }
    }

    // --- Install -----------------------------------------------------------
    let apk_names: Vec<String> = apk_paths
        .iter()
        .map(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.display().to_string())
        })
        .collect();
    let path_strs: Vec<String> = apk_paths
        .iter()
        .map(|p| p.display().to_string())
        .collect();
    let install_text = if cfg.skip_install {
        // Resume mode: FGO is already installed (and possibly running
        // mid-download) in the restored snapshot. install-multiple -r
        // would kill the running process and discard its in-RAM download
        // state, so skip it; the pm path check below still verifies the
        // package is present.
        s.steps.push(
            "--skip-install set: skipping adb install-multiple (resuming restored session)"
                .to_string(),
        );
        if cfg.no_reinstall {
            s.steps.push(
                "--no-reinstall also set: --skip-install dominates (no relaunch, no Houdini push/wait)"
                    .to_string(),
            );
        }
        String::new()
    } else if cfg.no_reinstall {
        // Operator-asserted fast path: the persistent disk already has
        // these splits from a prior run, so don't pay install-multiple
        // again. Unlike --skip-install this is not a snapshot resume:
        // the Houdini push above and the bridge wait below already ran,
        // and the monkey launch below still runs. The strict
        // `pm path` prefix + version checks below are the verification
        // (a stale/absent install fails there, not silently here).
        s.steps.push(
            "--no-reinstall set: skipping adb install-multiple (operator asserts persistent disk already has splits; pm path/version verify below)"
                .to_string(),
        );
        String::new()
    } else {
        let mut install_args: Vec<&str> = vec!["install-multiple", "-r"];
        install_args.extend(path_strs.iter().map(|s| s.as_str()));
        // Reconnect + one retry: a prior adb push failure can wedge the sync
        // session ("failed to write" on the host side).
        let addr = s.adb_addr.clone();
        let _ = s.adb_raw(&["connect", &addr], Duration::from_secs(10));
        let mut install_out = s
            .adb_device(&install_args, Duration::from_secs(600))
            .unwrap_or_else(|| "<adb install-multiple produced no output>".to_string());
        if !install_out.contains("Success") {
            s.steps
                .push("install-multiple did not report Success; reconnecting and retrying once".to_string());
            let _ = s.adb_raw(&["connect", &addr], Duration::from_secs(10));
            install_out = s
                .adb_device(&install_args, Duration::from_secs(600))
                .unwrap_or_else(|| "<adb install-multiple produced no output>".to_string());
        }
        let text = install_out.trim().to_string();
        s.steps.push(format!(
            "adb install-multiple [{}]: {}",
            apk_names.join(", "),
            text
        ));
        text
    };

    // One batched shell call for the `pm path` verify and the package
    // version/ABI info (previously two sequential roundtrips): the
    // `package:` line is the pm-path answer, the remaining lines are
    // the dumpsys package grep. Timeout matches the old dumpsys call.
    let pkg_out = s
        .adb_shell(
            "pm path com.aniplex.fategrandorder; dumpsys package com.aniplex.fategrandorder | grep -iE 'primaryCpuAbi|secondaryCpuAbi|versionName|codePath|legacyNativeLibrary'",
            Duration::from_secs(15),
        )
        .unwrap_or_default();
    let pm_path = pkg_out
        .lines()
        .find(|l| l.trim().starts_with("package:"))
        .map(|l| l.trim().to_string())
        .unwrap_or_default();
    s.steps.push(format!("pm path: {pm_path}"));
    // Require the canonical `pm path` prefix in every mode (an error
    // string must not false-pass; the batched parse above yields
    // either that line or an empty string). This matches the old
    // resume-mode rule and tightens the fresh-install rule, whose old
    // "any non-empty output" check could pass on an error message.
    let package_present = pm_path.starts_with("package:");
    let install_ok = (cfg.skip_install || cfg.no_reinstall || install_text.contains("Success"))
        && package_present;

    let info_lines: Vec<&str> = pkg_out
        .lines()
        .filter(|l| !l.trim().starts_with("package:"))
        .collect();
    let info = info_lines.join("\n").trim().to_string();
    if !info.is_empty() {
        s.steps.push(format!("package info:\n{info}"));
    }

    // Capture logcat (full dump to file + filtered highlights) at any exit.
    // Returns the raw dump so callers can classify init failures from it.
    let capture_logcat = |s: &mut AndroidSession| -> Option<String> {
        let lc = s.adb_device(&["logcat", "-d"], Duration::from_secs(90))?;
        let path = screendump_dir.join("fgo-logcat.txt");
        let _ = std::fs::write(&path, &lc);
        let hits = logcat_highlights(&lc);
        if !hits.is_empty() {
            s.steps.push(format!(
                "logcat highlights ({} shown, full dump {}):\n{}",
                hits.len(),
                path.display(),
                hits.join("\n")
            ));
        } else {
            s.steps
                .push(format!("logcat: no highlighted lines (full dump {})", path.display()));
        }
        Some(lc)
    };

    if !install_ok {
        let sd = s.screendump(&screendump_dir.join("fgo-install-fail.png"));
        s.steps.push(format!("screendump: {sd}"));
        let _ = capture_logcat(&mut s);
        let _ = s.shutdown();
        let _ = s.serial_log_text();
        return Err(format!(
            "{}\nfgo-test INSTALL FAILED (see install / pm path steps above; NO_MATCHING_ABIS \
             means this guest lacks the split's ABI/bridge)",
            s.steps.join("\n")
        )
        .into());
    }

    // --- Wait for the native bridge translator (Houdini) -------------------
    // libnb stays disabled until the boot-time nativebridge service has
    // loaded Houdini, which historically waits for net.dns1 (framework DNS)
    // — that only appears after the eth0 rename + DHCP on a serial-diag
    // resend. Poll for libhoudini.so, pumping serial meanwhile; launch
    // anyway after the budget so we always get a classification.
    let mut houdini_ready = false;
    if cfg.skip_install {
        // Restored session: the bridge is already loaded (the game is
        // running under it); polling for libhoudini.so would just burn
        // minutes on guests whose bridge is not Houdini (Bliss 16).
        houdini_ready = true;
        s.steps.push(
            "--skip-install set: skipping nativebridge-ready wait (restored session)"
                .to_string(),
        );
    } else {
        // Bliss 16's bridge is libndk_translation, not Houdini: there is
        // no non-empty /system/lib/libhoudini.so on that guest (absent or
        // a 0-byte placeholder), so the READY poll below would burn its
        // full 24x10s budget on every cold run before launching anyway.
        // One getprop pre-check (10s): if the bridge is ndk_translation,
        // skip the poll. A libhoudini.so / empty / unknown value, and any
        // adb failure (None), fall through to the Houdini poll unchanged.
        // persist.sys.nativebridge is fetched alongside for context; it
        // is normally "1"/empty, not a bridge library name.
        let bridge_prop = s
            .adb_shell(
                "getprop ro.dalvik.vm.native.bridge; getprop persist.sys.nativebridge",
                Duration::from_secs(10),
            )
            .map(|o| o.trim().replace('\n', " "))
            .unwrap_or_default();
        if bridge_prop.contains("ndk_translation") {
            houdini_ready = true;
            s.steps
                .push("nativebridge check: libndk_translation (no libhoudini wait)".to_string());
        }
        if !houdini_ready {
            for _ in 0..24 {
                if let Some(out) = s.adb_shell(
                    "test -s /system/lib/libhoudini.so && echo READY; getprop init.svc.nativebridge; getprop net.dns1",
                    Duration::from_secs(10),
                ) {
                    let flat = out.trim().replace('\n', " ");
                    s.steps.push(format!("nativebridge check: {flat}"));
                    if flat.contains("READY") {
                        houdini_ready = true;
                        break;
                    }
                }
                s.wait_seconds(Duration::from_secs(10));
            }
        }
    }
    s.steps
        .push(format!("houdini ready before launch: {houdini_ready}"));

    // --- Launch ------------------------------------------------------------
    // Enlarge logcat buffers (default 256 KB evicts the game's lines under
    // Play-services spam within a minute — verified), then clear so the
    // post-launch dump contains the game's whole lifetime.
    if cfg.skip_install {
        // Resume mode: preserve the restored session's logcat (the
        // download's history) to a host file, then enlarge + clear the
        // guest buffers exactly like a fresh launch. Clearing after
        // preserving scopes the end-of-run init/render classification to
        // the resumed epoch — scanning the whole restored buffer could
        // flip a clean resumed run on a pre-restore crash signature —
        // and the 16M enlarge prevents eviction of the resumed history.
        match s.adb_device(&["logcat", "-d"], Duration::from_secs(90)) {
            Some(lc) => {
                let path = screendump_dir.join("fgo-logcat-restored.txt");
                let _ = std::fs::write(&path, &lc);
                s.steps.push(format!(
                    "--skip-install: preserved restored-session logcat -> {} ({} bytes); clearing guest buffers for resumed-epoch classification",
                    path.display(),
                    lc.len()
                ));
            }
            None => s.steps.push(
                "--skip-install: could not dump restored-session logcat before clearing (continuing)"
                    .to_string(),
            ),
        }
        let _ = s.adb_shell(
            "for b in main system crash events radio; do logcat -b $b -G 16M; done; logcat -c",
            Duration::from_secs(30),
        );
    } else {
        let _ = s.adb_shell(
            "for b in main system crash events radio; do logcat -b $b -G 16M; done; logcat -c",
            Duration::from_secs(30),
        );
    }
    // One batched shell call replaces the old diagnostic grep, the
    // immersive seed put, and the policy_control get (three sequential
    // roundtrips): the greps run first (pre-seed state, exactly the old
    // diagnostic), then the put, then an `echo PCVAL` marker separates
    // the policy_control value the conditional put below branches on.
    // The 20 s timeout matches the old diagnostic call.
    let mut policy_control = String::new();
    if let Some(out) = s.adb_shell(
        "settings list global | grep -i immers; settings list secure | grep -i immers; settings put secure immersive_mode_confirmations confirmed; echo PCVAL; settings get global policy_control",
        Duration::from_secs(20),
    ) {
        let (diag, pc) = out.split_once("PCVAL").unwrap_or((out.as_str(), ""));
        let flat = diag.trim().replace('\n', " ");
        s.steps.push(format!("immersive settings: {flat}"));
        policy_control = pc.trim().to_string();
    }
    // Pre-seed the immersive-mode confirmation so the "Viewing full screen"
    // cling never appears (it held input focus for whole runs). Research
    // (AOSP Pie ImmersiveModeConfirmation): the window is owned by
    // system_server/PhoneWindowManager (not SystemUI); the key is
    // Settings.Secure.IMMERSIVE_MODE_CONFIRMATIONS and the ONLY value that
    // counts is the literal string "confirmed" (case-sensitive) — a package
    // list, as seeded previously, always evaluates false. The cached value
    // is refreshed live by a settings observer, so seeding before launch
    // works. Also set policy_control's immersive.preconfirms as a second,
    // per-package suppression layer (PolicyControl.disableImmersiveConfirmation).
    {
        // The secure seed put and the policy_control get already ran
        // in the batched call above; only the conditional
        // policy_control put (first-ever run on this disk) remains.
        if policy_control.is_empty() || policy_control == "null" {
            let _ = s.adb_shell(
                "settings put global policy_control immersive.preconfirms=com.aniplex.fategrandorder",
                Duration::from_secs(10),
            );
        }
        let verify = s
            .adb_shell(
                "settings get secure immersive_mode_confirmations; settings get global policy_control",
                Duration::from_secs(10),
            )
            .map(|o| o.trim().replace('\n', " "))
            .unwrap_or_default();
        s.steps
            .push(format!("immersive_mode_confirmations=confirmed seeded (verify: {verify})"));
    }
    // Pre-seed the default HOME activity so a fresh DATA disk does not pop
    // the "Select a Home app" ResolverActivity picker (Launcher3QuickStep
    // vs Taskbar, both HOME candidates at priority 0 in the Android-x86 9
    // image) over the monkey launch. Pie-era mechanism (AOSP
    // android-9.0.0_r1 PackageManagerShellCommand#runSetHomeActivity):
    // `pm set-home-activity [--user USER_ID] <component>` writes the
    // preferred-activity record for MAIN+HOME; RoleManager/`cmd role` only
    // exists from Android 10 and there is no `default_home_app` secure
    // setting on Pie. Component verified in the staged system image
    // (/system/priv-app/Launcher3QuickStep/Launcher3QuickStep.apk manifest):
    // com.android.launcher3/.Launcher. One batched shell call probes and
    // acts guest-side: it only sets home when launcher3 is a HOME candidate
    // AND (the resolver is foreground OR `pm resolve-activity --brief` does
    // not report isDefault=true), so a guest with a different/default home
    // (Bliss) is left untouched and a failed validation is only step-logged.
    // An already-visible picker is dismissed with BACK (coordinate-free,
    // pre-monkey only). Best-effort: failures are logged, never fatal.
    if let Some(out) = s.adb_shell(
        "f=$(dumpsys window windows 2>/dev/null | grep mCurrentFocus); echo \"focus=$f\"; r=$(pm resolve-activity --brief -a android.intent.action.MAIN -c android.intent.category.HOME 2>/dev/null); echo \"resolve=$r\"; q=$(pm query-activities --brief -a android.intent.action.MAIN -c android.intent.category.HOME 2>/dev/null); echo \"homeq=$q\"; case \"$q\" in *com.android.launcher3/.Launcher*) cand=yes;; *) cand=no;; esac; echo \"launcher3-home-candidate=$cand\"; case \"$f$r\" in *ResolverActivity*) act=dismiss;; *isDefault=true*) act=noop;; *) act=set;; esac; if [ \"$cand\" = yes ] && [ \"$act\" != noop ]; then echo \"sethome=$(pm set-home-activity com.android.launcher3/.Launcher 2>&1)\"; fi; if [ \"$act\" = dismiss ]; then input keyevent 4; echo dismissed-resolver-via-back; fi",
        Duration::from_secs(20),
    ) {
        let flat = out.trim().replace('\n', " ");
        if !flat.is_empty() {
            s.steps.push(format!("home picker pre-seed: {flat}"));
        }
    }
    // Unlock again right before launch (keyguard re-locks during install).
    let _ = s.adb_shell(
        "wm dismiss-keyguard; input keyevent 82; input swipe 512 720 512 250 400",
        Duration::from_secs(15),
    );
    s.wait_keyguard_dismissed(Duration::from_secs(2));
    // Baseline tombstone listing for the drive/late early-exit poll: a
    // stale tombstone from a previous crashed run on this persistent
    // disk must not trigger it; only a NEW tombstone file counts.
    let tombstone_baseline = s
        .adb_shell(
            "ls /storage/emulated/0/Android/data/com.aniplex.fategrandorder/files/ 2>/dev/null | grep tombstone",
            Duration::from_secs(10),
        )
        .unwrap_or_default();
    // Pre-launch props (--setprop, repeatable): one batched shell call,
    // after the bridge wait above and immediately before launch so
    // late-bound readers (app startup / zygote fork) see them; early
    // init/zygote/system_server readers already ran (see the
    // `setprops` field docs). Runs even on --skip-install resume: the
    // operator asked for the props, but nothing relaunches to consume
    // startup-only ones there.
    {
        let valid: Vec<&String> = cfg
            .setprops
            .iter()
            .filter(|p| p.split_once('=').map_or(false, |(k, _)| !k.is_empty()))
            .collect();
        if !valid.is_empty() {
            let batch = valid
                .iter()
                .map(|p| {
                    let (k, v) = p.split_once('=').unwrap_or((p.as_str(), ""));
                    format!("setprop {k} {v}")
                })
                .collect::<Vec<_>>()
                .join("; ");
            let _ = s.adb_shell(&batch, Duration::from_secs(15));
            for p in &valid {
                s.steps.push(format!("setprop (pre-launch): {p}"));
            }
        }
    }
    let launch_out = if cfg.skip_install {
        // Resume mode: FGO is already running in the restored snapshot;
        // a fresh LAUNCHER intent could reset the foreground activity
        // (and with it the in-flight download). Drive taps below take
        // over from the current screen instead.
        if cfg.launch_unity_extra.is_some() {
            s.steps.push(
                "--skip-install set: ignoring --launch-unity-extra (resume never relaunches)"
                    .to_string(),
            );
        }
        "<skipped: --skip-install resume; game already running>".to_string()
    } else if let Some(extra) = &cfg.launch_unity_extra {
        // --launch-unity-extra: same preceding unlock/immersive/bridge
        // flow, but start the Unity player activity directly with the
        // operator's unity extra (double-quoted through adb shell).
        let cmd = format!(
            "am start -n com.aniplex.fategrandorder/jp.delightworks.Fgo.player.AndroidPlugin -e unity \"{extra}\""
        );
        s.adb_shell(&cmd, Duration::from_secs(30))
            .map(|o| o.trim().to_string())
            .unwrap_or_default()
    } else {
        s.adb_shell(
            "monkey -p com.aniplex.fategrandorder -c android.intent.category.LAUNCHER 1",
            Duration::from_secs(30),
        )
        .map(|o| o.trim().to_string())
        .unwrap_or_default()
    };
    s.steps.push(format!(
        "launch ({}): {launch_out}",
        if cfg.launch_unity_extra.is_some() && !cfg.skip_install {
            "am start -e unity"
        } else {
            "monkey"
        }
    ));

    // Early dumps: under Houdini the game may render briefly then crash, so
    // capture inside the first seconds, not just at 20 s. Poll for FGO in
    // the foreground inside the first 6 s window instead of always
    // sleeping it blind: on fast guests the activity resumes in ~1-3 s
    // and the first frame can be taken then. Polls only start in the
    // first 4 s (2 s timeout each), so overshoot past 6 s is bounded by
    // one poll; if FGO is not seen, the remainder of the window is
    // waited out exactly as before (an empty/failed poll means the
    // dumpsys shape differs on this guest — same fallback). The 12 s,
    // 20 s, and 45 s evidence frames below keep their waits unchanged.
    let launch_start = Instant::now();
    let mut fgo_foreground = false;
    while launch_start.elapsed() < Duration::from_secs(4) {
        match s.adb_shell(
            "dumpsys window windows | grep mCurrentFocus",
            Duration::from_secs(2),
        ) {
            Some(out) if out.contains("com.aniplex.fategrandorder") => {
                fgo_foreground = true;
                break;
            }
            Some(out) if !out.trim().is_empty() => {
                s.wait_seconds(Duration::from_millis(500));
            }
            _ => break,
        }
    }
    if fgo_foreground {
        s.steps
            .push("launch poll: FGO foreground before 6s frame".to_string());
    } else {
        s.wait_seconds(Duration::from_secs(6).saturating_sub(launch_start.elapsed()));
    }
    let sd0 = s.screendump(&screendump_dir.join("fgo-launch-6s.png"));
    s.steps.push(format!("screendump@6s: {sd0}"));
    s.wait_seconds(Duration::from_secs(6));
    let sd0b = s.screendump(&screendump_dir.join("fgo-launch-12s.png"));
    s.steps.push(format!("screendump@12s: {sd0b}"));
    s.wait_seconds(Duration::from_secs(8));
    let sd1 = s.screendump(&screendump_dir.join("fgo-launch-20s.png"));
    s.steps.push(format!("screendump@20s: {sd1}"));
    let focus = s
        .adb_shell(
            "dumpsys window windows | grep -iE 'mCurrentFocus|mFocusedApp'; dumpsys activity activities 2>/dev/null | grep -iE 'mResumedActivity|topResumedActivity' | head -3",
            Duration::from_secs(15),
        )
        .map(|o| o.trim().to_string())
        .unwrap_or_default();
    s.steps.push(format!("foreground: {focus}"));

    s.wait_seconds(Duration::from_secs(25));
    let sd2 = s.screendump(&screendump_dir.join("fgo-launch-45s.png"));
    s.steps.push(format!("screendump@45s: {sd2}"));
    s.steps.push(capture_smaps(&s, screendump_dir, "45s"));

    if s.serial_diag_sent && !should_skip_drive_taps(cfg) {
    // --- Userspace stack sample (eu-stack) ----------------------------------
    // UnityMain burns CPU with zero network/file syscalls (strace-verified):
    // a userspace spin. eu-stack (ptrace unwind, no signals -- SIGQUIT dumps
    // crash under Houdini) shows whether it loops in guest code, in the
    // Houdini translator, or on a lock. Runs on the whole process; the
    // UnityMain thread section is the interesting part.
    {
        let stc_dir = PathBuf::from("images/strace-guest");
        if stc_dir.join("eu-stack").exists() {
            if let Some(pid_out) = s.adb_shell("pidof com.aniplex.fategrandorder", Duration::from_secs(10)) {
                let pid = pid_out.trim().to_string();
                if !pid.is_empty() {
                    // Push pcdump fresh every run (guest /data persists across
                    // runs; a stale binary would run instead).
                    let _ = s.adb_device(
                        &["push", &stc_dir.join("pcdump").display().to_string(), "/data/local/tmp/stc/pcdump"],
                        Duration::from_secs(30),
                    );
                    s.suppress_diag_resend = true;
                    s.wait_serial_idle(Duration::from_secs(30));
                    // Full-syscall trace of the UnityMain thread alone (lowest
                    // UnityMain tid): distinguishes a pure userspace spin
                    // (almost no syscalls) from a futex/clock wait loop.
                    s.serial_send_line(&format!(
                        "chmod 755 /data/local/tmp/stc/pcdump; /data/local/tmp/stc/pcdump {pid} 16 150 >/data/local/tmp/pc.log 2>&1; echo PC-DONE; chmod 644 /data/local/tmp/pc.log; wc -l /data/local/tmp/pc.log"
                    ));
                    s.wait_seconds(Duration::from_secs(25));
                    s.suppress_diag_resend = false;
                    let eu_dest = screendump_dir.join("fgo-pc.txt");
                    if let Some(out) = s.adb_device(
                        &["pull", "/data/local/tmp/pc.log", &eu_dest.display().to_string()],
                        Duration::from_secs(60),
                    ) {
                        s.steps.push(format!(
                            "pc-dump pulled -> {} ({} bytes): {}",
                            eu_dest.display(),
                            size_of(&eu_dest),
                            out.trim().replace('\n', " ")
                        ));
                    } else {
                        s.steps.push("pc-dump pull failed (see serial log PC-DONE)".to_string());
                    // Pull translator libs for host-side symbolization of the
                    // sampled PCs (best-effort; paths from the maps dump).
                    for (remote, local) in [
                        ("/system/lib/libhoudini.so", "guest-libhoudini.so"),
                        ("/system/lib/arm/nb/libtcb.so", "guest-libtcb.so"),
                    ] {
                        let dest = screendump_dir.join(local);
                        let _ = s.adb_device(&["pull", remote, &dest.display().to_string()], Duration::from_secs(60));
                    }
                    }
                }
            }
        }
    }

    if s.serial_diag_sent {
    } else {
        s.steps.push("skipping pc-dump: no guest serial shell (diag never sent)".to_string());
    }
    // --- Stall snapshot (non-invasive, root serial) -------------------------
    // SIGQUIT thread dumps are NOT usable here — ART suspends threads to
    // walk stacks and the translated UnityMain thread SIGSEGVs under
    // Houdini instead (verified). Instead: suppress diag resends (they
    // flood the serial queue for tens of seconds), wait for serial idle,
    // push a snapshot script via adb, and invoke it with one short root
    // serial line. Output lands in the serial log: per-thread
    // comm/state/wchan + kernel stack distinguishes futex/lock waits,
    // connect/recv network waits, and busy loops; fd->socket-inode mapping
    // against /proc/net/tcp{,6} shows the game's own connections + states.
    s.suppress_diag_resend = true;
    if let Some(pid_out) = s.adb_shell("pidof com.aniplex.fategrandorder", Duration::from_secs(10)) {
        let pid = pid_out.trim().to_string();
        s.steps.push(format!("game pid for stall snapshot: {pid}"));
        if !pid.is_empty() {
            // Sockets first (fd->inode->/proc/net/tcp state attributes the
            // game's own connections), then one line per thread (STATE from
            // /proc/<tid>/status — $3 of stat mis-parses when comm contains
            // spaces), then kernel stacks only for the likely-native threads.
            let snap_script = "#!/system/bin/sh\npid=$1\necho SNAP-BEGIN pid=$pid\necho SNAP-SOCKETS\nfor f in /proc/$pid/fd/*; do link=$(readlink $f 2>/dev/null); case \"$link\" in socket:*) ino=$(echo $link | sed 's/socket:\\[\\([0-9]*\\)\\]/\\1/'); grep -h \" $ino \" /proc/net/tcp /proc/net/tcp6 2>/dev/null | sed \"s/^/SOCK$ino /\";; esac; done\necho SNAP-THREADS\nfor d in /proc/$pid/task/*; do t=$(basename $d); echo \"TID $t COMM $(cat $d/comm 2>/dev/null) STATE $(grep ^State: $d/status 2>/dev/null | cut -f2-) WCHAN $(cat $d/wchan 2>/dev/null)\"; done\necho SNAP-STACKS\nfor d in /proc/$pid/task/*; do c=$(cat $d/comm 2>/dev/null); case \"$c\" in *Unity*|*unity*|*il2cpp*|*cri*|*CRI*|*Game*|*Thread*|*pool*) echo \"STACK $(basename $d) $c\"; cat $d/stack 2>/dev/null | head -5;; esac; done\necho SNAP-CPU\nawk '{print \"PIDSTAT utime_stime\", $14, $15}' /proc/$pid/stat\nfor d in /proc/$pid/task/*; do c=$(cat $d/comm 2>/dev/null); case \"$c\" in UnityMain) echo \"TIDSTAT $(basename $d) $(awk '{print $14, $15}' $d/stat 2>/dev/null)\";; esac; done\necho SNAP-DATA\nls -la /data/data/com.aniplex.fategrandorder/files 2>&1 | head -30\necho SNAP-DATA2\ndu -sh /data/data/com.aniplex.fategrandorder/files /data/media/0/Android/data/com.aniplex.fategrandorder 2>&1; find /data/media/0/Android/data/com.aniplex.fategrandorder -maxdepth 3 2>/dev/null | head -40; df -h /data /storage/emulated 2>/dev/null | head -6; echo SNAP-FILES; find /data/data/com.aniplex.fategrandorder/files/data /data/data/com.aniplex.fategrandorder/files/Unity -type f 2>/dev/null | head -25; ls -la /data/data/com.aniplex.fategrandorder/files/data 2>/dev/null | head -15\necho SNAP-IO\ncat /proc/$pid/io 2>/dev/null\necho SNAP-DU\ndu -sm /data/data/com.aniplex.fategrandorder/files/* /data/data/com.aniplex.fategrandorder/files/.[!.]* 2>/dev/null | sort -rn | head -15; echo SNAP-EXT; find /data/media/0/Android/data/com.aniplex.fategrandorder 2>/dev/null | head -30; du -sm /data/media/0/Android/data/com.aniplex.fategrandorder/* 2>/dev/null | head\necho SNAP-END\n";
            let script_path = std::env::temp_dir().join("zero-sail-snap.sh");
            if std::fs::write(&script_path, snap_script).is_ok() {
                let _ = s.adb_device(
                    &[
                        "push",
                        &script_path.display().to_string(),
                        "/data/local/tmp/snap.sh",
                    ],
                    Duration::from_secs(30),
                );
            }
            s.serial_send_line("ping -c 2 -W 3 game.fate-go.jp; ping -c 2 -W 3 data.fate-go.jp; getprop net.dns1");
            s.wait_seconds(Duration::from_secs(10));
            s.wait_serial_idle(Duration::from_secs(45));
            // chmod 644: the log is root-created and the adb shell user
            // otherwise gets Permission denied reading it back.
            s.serial_send_line(&format!("sh /data/local/tmp/snap.sh {pid} >/data/local/tmp/snap.log 2>&1; chmod 644 /data/local/tmp/snap.log; echo SNAP-DONE; head -300 /data/local/tmp/snap.log"));
            s.wait_seconds(Duration::from_secs(30));
            let snap_dest = screendump_dir.join("fgo-stall-snapshot.txt");
            if let Some(out) = s.adb_device(
                &["pull", "/data/local/tmp/snap.log", &snap_dest.display().to_string()],
                Duration::from_secs(30),
            ) {
                s.steps.push(format!(
                    "stall snapshot pulled -> {}: {}",
                    snap_dest.display(),
                    out.trim().replace('\n', " ")
                ));
            }
            if let Some(out) = s.adb_shell("head -60 /data/local/tmp/snap.log", Duration::from_secs(15)) {
                s.steps.push(format!(
                    "stall snapshot (first lines): {}",
                    out.trim().replace('\n', " ")
                ));
            }
        }
    }
    // Reset unconditionally: the suppress above is set BEFORE the pid
    // check, so an empty pid (game crashed) must not leave the 60 s
    // diag resend (network repair) suppressed for the rest of the run.
    s.suppress_diag_resend = false;

    if s.serial_diag_sent {
    } else {
        s.steps.push("skipping stall snapshot: no guest serial shell (diag never sent)".to_string());
    }
    // --- Network syscall trace (strace, 30 s) -------------------------------
    // Decisive stall diagnostic: shows exactly which sockets the game pumps
    // (connect/poll/recv/send patterns) while UnityMain burns CPU. Uses a
    // host-fetched Alpine strace (images/strace-guest/, see
    // scripts/prepare-linux-smoke.py cache) run via the musl loader as root
    // from the serial shell (ptrace needs root; adb shell uid cannot).
    {
        let stc_dir = PathBuf::from("images/strace-guest");
        let strace_bin = stc_dir.join("strace");
        let loader = stc_dir.join("ld-musl-x86_64.so.1");
        if strace_bin.exists() && loader.exists() {
            if let Some(pid_out) = s.adb_shell("pidof com.aniplex.fategrandorder", Duration::from_secs(10)) {
                let pid = pid_out.trim().to_string();
                if !pid.is_empty() {
                    let _ = s.adb_shell("mkdir -p /data/local/tmp/stc", Duration::from_secs(10));
                    // Push every fetched tool file (strace binary + musl
                    // loader + elfutils/zlib/etc libs) by basename.
                    if let Ok(entries) = std::fs::read_dir(&stc_dir) {
                        let mut files: Vec<PathBuf> = entries
                            .flatten()
                            .map(|e| e.path())
                            .filter(|p| p.is_file())
                            .collect();
                        files.sort();
                        for f in files {
                            let name = f
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into_owned();
                            let remote = format!("/data/local/tmp/stc/{name}");
                            let _ = s.adb_device(
                                &["push", &f.display().to_string(), &remote],
                                Duration::from_secs(60),
                            );
                        }
                    }
                    let _ = s.adb_shell(
                        "chmod 755 /data/local/tmp/stc/strace /data/local/tmp/stc/ld-musl-x86_64.so.1",
                        Duration::from_secs(10),
                    );
                    s.suppress_diag_resend = true;
                    s.wait_serial_idle(Duration::from_secs(30));
                    s.serial_send_line(&format!(
                        "/data/local/tmp/stc/ld-musl-x86_64.so.1 --library-path /data/local/tmp/stc /data/local/tmp/stc/strace -f -p {pid} -e trace=network -tt -o /data/local/tmp/strace.log & echo STRACE-STARTED"
                    ));
                    s.wait_seconds(Duration::from_secs(35));
                    s.serial_send_line("pkill strace; sleep 1; pkill -9 strace; echo STRACE-KILLED; chmod 644 /data/local/tmp/strace.log; wc -l /data/local/tmp/strace.log");
                    s.wait_seconds(Duration::from_secs(8));
                    s.suppress_diag_resend = false;
                    let strace_dest = screendump_dir.join("fgo-strace.txt");
                    if let Some(out) = s.adb_device(
                        &["pull", "/data/local/tmp/strace.log", &strace_dest.display().to_string()],
                        Duration::from_secs(60),
                    ) {
                        s.steps.push(format!(
                            "strace pulled -> {} ({} bytes): {}",
                            strace_dest.display(),
                            size_of(&strace_dest),
                            out.trim().replace('\n', " ")
                        ));
                    } else {
                        s.steps.push("strace pull failed (see serial log for STRACE-STARTED)".to_string());
                    }
                }
            }
        } else {
            s.steps.push(format!(
                "strace guest tools not found under {}; skipping syscall trace",
                stc_dir.display()
            ));
        }
    }

    } else {
        s.steps.push(if should_skip_drive_taps(cfg) {
            "--no-drive-taps set: skipping pc-dump/stall-snapshot/strace diagnostics (hands-off session)"
                .to_string()
        } else {
            "skipping strace: no guest serial shell (diag never sent)".to_string()
        });
    }
    // --- Drive input toward Rank B/C ---------------------------------------
    // The opening disclaimer screen is static (identical frames 12s-45s):
    // it advances on tap. Dismiss the immersive-mode confirmation toast,
    // then tap center at intervals, screendumping after each tap so the
    // classification (title? download prompt? progressed?) is visible.
    // Tap coordinates are fractions of the guest display (`wm size`).
    let (mut disp_w, mut disp_h) = (1024u32, 768u32);
    if let Some(sz) = s.adb_shell("wm size", Duration::from_secs(10)) {
        s.steps.push(format!("wm size: {}", sz.trim().replace('\n', " ")));
        if let Some(dims) = sz.split('x').last() {
            // "Physical size: 1024x768" — width was before the 'x'.
            let nums: Vec<u32> = sz
                .split(|c: char| !c.is_ascii_digit())
                .filter_map(|p| p.parse().ok())
                .collect();
            if nums.len() >= 2 {
                disp_w = nums[nums.len() - 2];
                disp_h = nums[nums.len() - 1];
                let _ = dims;
            }
        }
    }
    let tap = |s: &mut AndroidSession, fx: f32, fy: f32| {
        let x = (fx * disp_w as f32) as u32;
        let y = (fy * disp_h as f32) as u32;
        s.adb_shell(&format!("input tap {x} {y}"), Duration::from_secs(10));
    };
    // Dismiss the immersive-mode confirmation first if it still appears
    // (correct seeding above should prevent it): it holds input focus, so
    // taps to the game behind it do nothing (verified). Pixel-verified GOT
    // IT button: glyphs at x 597-638, y 197-206 on the 1024x768 display
    // (center ~617,202) — the earlier tap variants at y~261-269 landed BELOW
    // the bubble (bottom edge y=249) and passed through to the game. BACK
    // is a no-op on this window by design (no key handler), so taps only.
    if should_skip_drive_taps(cfg) {
        s.steps.push(
            "--no-drive-taps set: skipping immersive-toast dismiss taps, drive taps, and late taps"
                .to_string(),
        );
    }
    let toast_attempts = if should_skip_drive_taps(cfg) { 0 } else { 4 };
    for attempt in 1..=toast_attempts {
        let f = s
            .adb_shell(
                "dumpsys window windows | grep mCurrentFocus; dumpsys activity activities 2>/dev/null | grep -iE 'mResumedActivity|topResumedActivity' | head -3",
                Duration::from_secs(10),
            )
            .unwrap_or_default();
        if !f.contains("ImmersiveModeConfirmation") {
            s.steps.push(format!(
                "immersive toast gone (attempt {attempt}): {}",
                f.trim().replace('\n', " ")
            ));
            break;
        }
        let (fx, fy) = match attempt % 3 {
            0 => (0.603, 0.263), // GOT IT glyph center (617,202 @1024x768)
            1 => (0.615, 0.262),
            _ => (0.590, 0.260),
        };
        tap(&mut s, fx, fy);
        s.steps
            .push(format!("immersive dismiss attempt {attempt}: tap GOT IT ({fx},{fy})"));
        s.wait_seconds(Duration::from_secs(2));
        if attempt == 4 {
            let sd = s.screendump(&screendump_dir.join("fgo-drive-0.png"));
            s.steps.push(format!("screendump@drive0 (toast still up?): {sd}"));
        }
    }
    // (fraction-x, fraction-y, wait-after-secs, label)
    let all_drive_taps: &[(f32, f32, u64, &str)] = &[
        (0.50, 0.50, 20, "tap center (advance splash)"),
        (0.50, 0.50, 20, "tap center again"),
        // Data-update confirmation dialog (reached on Bliss): right button
        // データ更新開始 "start data update" at ~(0.64,0.71); left is Cancel.
        (0.64, 0.71, 30, "tap data-update START (right button)"),
        (0.50, 0.50, 20, "tap center (post-download prompt?)"),
        (0.50, 0.50, 25, "tap center (late transition?)"),
    ];
    let drive_taps: &[(f32, f32, u64, &str)] = if should_skip_drive_taps(cfg) {
        &[]
    } else {
        all_drive_taps
    };
    // Early exit on a fatal game crash: once a hard-fatal signature is
    // seen in the drive/late loops (never during the launch-frames
    // phase above), skip the remaining rounds and fall through to the
    // final logcat dump + classification instead of burning minutes of
    // taps/waits on a dead game. Applies identically to --skip-install
    // resumed sessions shepherded through these same loops.
    let mut fatal_early_exit = false;
    // Phase-aware gone-game tracking for the drive/late loops (see
    // `GamePresenceTracker`): seeds seen-foreground from the launch
    // poll + 20 s focus query above, then adopts the main pid at this
    // seed poll. The seed adoption is foreground-ungated on purpose:
    // this is the first loop-epoch poll with a pidof capture (earlier
    // foreground sightings predate loop tracking and carried no pid),
    // and a wrong-token adoption can only make the tracker inert
    // (fail-safe), never trigger on its own - triggering additionally
    // requires that token to vanish from pidof while the foreground
    // is not FGO for 3 consecutive polls. The seed observe() itself
    // can never trigger (one poll).
    // Applies identically to --skip-install resumes shepherded through
    // these loops: a restored foreground sighting adopts the restored
    // session's live main pid here.
    let mut presence =
        GamePresenceTracker::new(fgo_foreground || focus.contains("com.aniplex.fategrandorder"));
    let seed_obs = poll_game_presence(&s, presence.main_pid);
    if presence.main_pid.is_none() {
        presence.main_pid = seed_obs.pids.first().copied();
    }
    let _ = presence.observe(&seed_obs);
    s.steps.push(format!(
        "game presence seed: seen_foreground_fgo={} main_pid={:?} pids={:?}",
        presence.seen_foreground_fgo, presence.main_pid, seed_obs.pids
    ));
    for (i, (fx, fy, wait, label)) in drive_taps.iter().enumerate() {
        tap(&mut s, *fx, *fy);
        s.steps
            .push(format!("drive tap {} ({label})", i + 1));
        s.wait_seconds(Duration::from_secs(*wait));
        let sd = s.screendump(&screendump_dir.join(format!("fgo-drive-{}.png", i + 1)));
        s.steps.push(format!("screendump@drive{}: {sd}", i + 1));
        s.steps.push(capture_smaps(&s, screendump_dir, &format!("drive{}", i + 1)));
        if fatal_game_signature_present(&s, &tombstone_baseline) {
            s.steps.push(
                "early exit: fatal game signature detected; skipping remaining rounds".to_string(),
            );
            fatal_early_exit = true;
            break;
        }
        // Tombstone-less death (e.g. self-SIGKILL after a VirGL hang):
        // the hard-fatal poll above stays silent, so also feed this
        // round's presence poll to the gone-game tracker. Precedence:
        // hard-fatal first (checked above), presence second; either
        // way `fatal_early_exit` skips the late loop and snapshot2 and
        // falls through to the final dump/classification.
        let presence_obs = poll_game_presence(&s, presence.main_pid);
        if presence.observe(&presence_obs) {
            s.steps.push(format!(
                "early exit: game process gone after foreground (main pid {:?} missing, foreground not FGO, {} consecutive polls); skipping remaining rounds",
                presence.main_pid, presence.missing_polls
            ));
            fatal_early_exit = true;
            break;
        }
    }
    if let Some(df) = s.adb_shell("df -h /data; du -sh /data/data/com.aniplex.fategrandorder 2>/dev/null", Duration::from_secs(20)) {
        s.steps.push(format!(
            "guest /data usage: {}",
            df.trim().replace('\n', " ")
        ));
    }
    // Late observation: first-frame times exceeded 2 minutes in prior runs
    // (Fully drawn +1m50s..+2m29s; a black transition frame appeared at the
    // last drive tap). Watch longer for the splash to advance on its own
    // (slow shader/scene load vs true stall), tapping center occasionally.
    let late_n = if should_skip_drive_taps(cfg) {
        0
    } else {
        late_rounds.max(1)
    };
    for i in 1..=late_n {
        if fatal_early_exit {
            break;
        }
        s.wait_seconds(Duration::from_secs(50));
        // Alternate center taps with the data-update START button position:
        // on slow guests (TCG) the dialog can appear well into the late
        // phase, after the fixed drive-tap sequence has passed.
        if i % 2 == 0 {
            tap(&mut s, 0.64, 0.71);
        } else {
            tap(&mut s, 0.50, 0.50);
        }
        s.wait_seconds(Duration::from_secs(5));
        let sd = s.screendump(&screendump_dir.join(format!("fgo-late-{i}.png")));
        s.steps.push(format!("screendump@late{i}: {sd}"));
        s.steps.push(capture_smaps(&s, screendump_dir, &format!("late{i}")));
        if fatal_game_signature_present(&s, &tombstone_baseline) {
            s.steps.push(
                "early exit: fatal game signature detected; skipping remaining rounds".to_string(),
            );
            fatal_early_exit = true;
            break;
        }
        // Same presence check as the drive loop (shared tracker state
        // carries across the phase boundary, so misses accumulated in
        // late drive rounds count here): hard-fatal first, presence
        // second, either skips the remaining late rounds.
        let presence_obs = poll_game_presence(&s, presence.main_pid);
        if presence.observe(&presence_obs) {
            s.steps.push(format!(
                "early exit: game process gone after foreground (main pid {:?} missing, foreground not FGO, {} consecutive polls); skipping remaining rounds",
                presence.main_pid, presence.missing_polls
            ));
            fatal_early_exit = true;
            break;
        }
    }
    if let Some(out) = s.adb_shell(
        "du -sh /data/data/com.aniplex.fategrandorder /data/media/0/Android/data/com.aniplex.fategrandorder 2>/dev/null; ls /data/data/com.aniplex.fategrandorder/files 2>/dev/null | head; ls /storage/emulated/0/Android/data/com.aniplex.fategrandorder/files 2>/dev/null | head -20",
        Duration::from_secs(30),
    ) {
        s.steps.push(format!(
            "game data dirs: {}",
            out.trim().replace('\n', " ")
        ));
    }

    if s.serial_diag_sent && !fatal_early_exit && !should_skip_drive_taps(cfg) {
    // Second stall snapshot (late): compare UnityMain state/CPU growth and
    // socket states against the first snapshot (spin vs park discrimination).
    s.suppress_diag_resend = true;
    if let Some(pid_out) = s.adb_shell("pidof com.aniplex.fategrandorder", Duration::from_secs(10)) {
        let pid2 = pid_out.trim().to_string();
        if !pid2.is_empty() {
            s.wait_serial_idle(Duration::from_secs(45));
            s.serial_send_line(&format!("sh /data/local/tmp/snap.sh {pid2} >/data/local/tmp/snap2.log 2>&1; chmod 644 /data/local/tmp/snap2.log; echo SNAP2-DONE"));
            s.wait_seconds(Duration::from_secs(25));
            let snap2_dest = screendump_dir.join("fgo-stall-snapshot2.txt");
            if let Some(out) = s.adb_device(
                &["pull", "/data/local/tmp/snap2.log", &snap2_dest.display().to_string()],
                Duration::from_secs(30),
            ) {
                s.steps.push(format!(
                    "stall snapshot2 pulled -> {}: {}",
                    snap2_dest.display(),
                    out.trim().replace('\n', " ")
                ));
            }
        }
    }
    // Unconditional reset (see first stall-snapshot block): an empty
    // pid must not leave diag resends suppressed for the rest of the run.
    s.suppress_diag_resend = false;

    } else if !fatal_early_exit {
        s.steps.push(if should_skip_drive_taps(cfg) {
            "--no-drive-taps set: skipping stall snapshot2 (hands-off session)".to_string()
        } else {
            "skipping stall snapshot2: no guest serial shell (diag never sent)".to_string()
        });
    }
    // Re-query focus after driving (the 20 s value may be stale).
    let focus = s
        .adb_shell(
            "dumpsys window windows | grep -iE 'mCurrentFocus|mFocusedApp'; dumpsys activity activities 2>/dev/null | grep -iE 'mResumedActivity|topResumedActivity' | head -3",
            Duration::from_secs(15),
        )
        .map(|o| o.trim().to_string())
        .unwrap_or_default();
    s.steps.push(format!("foreground after drive: {focus}"));

    if let Some(out) = s.adb_shell(
        "netstat -ant 2>/dev/null | head -25; echo ---; dumpsys connectivity | grep -iE 'NetworkAgentInfo|VALIDATED|mDefaultNetwork|Active default' | head -15",
        Duration::from_secs(25),
    ) {
        let flat = out.trim().replace('\n', " ");
        if !flat.is_empty() {
            s.steps.push(format!("guest sockets/connectivity: {flat}"));
        }
    }

    let logcat_text = capture_logcat(&mut s);
    if let Some(lc) = logcat_text.as_deref() {
        let dl: Vec<&str> = lc
            .lines()
            .filter(|l| {
                let low = l.to_ascii_lowercase();
                low.contains("download") && !low.contains("packagemanager")
            })
            .take(3)
            .collect();
        if !dl.is_empty() {
            s.steps.push(format!(
                "possible download activity in logcat:\n{}",
                dl.iter().map(|l| format!("  | {l}")).collect::<Vec<_>>().join("\n")
            ));
        }
    }
    // Pull the native tombstone if the game crashed (full register/backtrace
    // evidence beyond logcat's abbreviated CRASH lines).
    // Pull the newest tombstone (numbering increments per crash: _00, _01..).
    let tombstone_dest = screendump_dir.join("tombstone_00.txt");
    let tombstone_src = s
        .adb_shell(
            "ls /storage/emulated/0/Android/data/com.aniplex.fategrandorder/files/ 2>/dev/null | grep tombstone | sort | tail -1",
            Duration::from_secs(15),
        )
        .map(|o| {
            let name = o.trim().to_string();
            if name.is_empty() {
                "tombstone_00".to_string()
            } else {
                name
            }
        })
        .unwrap_or_else(|| "tombstone_00".to_string());
    let tombstone_remote =
        format!("/storage/emulated/0/Android/data/com.aniplex.fategrandorder/files/{tombstone_src}");
    if let Some(out) = s.adb_device(
        &[
            "pull",
            &tombstone_remote,
            &tombstone_dest.display().to_string(),
        ],
        Duration::from_secs(30),
    ) {
        s.steps.push(format!(
            "tombstone pull: {}",
            out.trim().replace('\n', " ")
        ));
    }
    let init_failed = logcat_text
        .as_deref()
        .map(|lc| lc.contains("unexpected e_machine") || lc.contains("Failed to load 'libmain.so'"))
        .unwrap_or(false);
    // Render-crash signature: process ran under Houdini, then UnityMain
    // aborted in nativeRender after a JNI call left a pending exception
    // (observed: NumberFormatException s == null from Integer.parseInt).
    let render_crashed = logcat_text
        .as_deref()
        .map(|lc| {
            lc.contains("No pending exception expected")
                || (lc.contains("signal 6 (SIGABRT)") && lc.contains("UnityMain"))
                || (lc.contains("signal 11 (SIGSEGV)") && lc.contains("UnityMain"))
        })
        .unwrap_or(false);
    if cfg.hold_open {
        let pre_park_launched = focus.contains("aniplex");
        s.steps.push(format!(
            "hold-open: pre-park evidence: launched={pre_park_launched} init_failed={init_failed} render_crashed={render_crashed} (final verdict uses this pre-park evidence)"
        ));
        park_hold_open(&mut s, screendump_dir, &mut presence);
    }
    s.maybe_save_snapshot_before_shutdown();
    let exited = s.shutdown();
    let _log = s.serial_log_text();
    match exited {
        Some(status) => s.steps.push(format!("QEMU exited ({status})")),
        None => s.steps.push("QEMU did not exit".to_string()),
    }

    let launched = focus.contains("aniplex");
    if render_crashed {
        Err(format!(
            "{}\nfgo-test BLOCKED AT RENDER: FGO launched and ran under the ARM bridge, then \
             crashed in UnityMain (SIGABRT/SIGSEGV or uncaught JNI pending exception; \
             see logcat highlights / tombstone)",
            s.steps.join("\n")
        )
        .into())
    } else if launched && !init_failed {
        s.steps.push(
            "fgo-test OK: FGO installed and launched (or resumed via --skip-install; foreground activity is FGO, no native-load failure in logcat); Rank A reached"
                .to_string(),
        );
        Ok(s.steps.join("\n"))
    } else if launched && init_failed {
        Err(format!(
            "{}\nfgo-test BLOCKED AT INIT: FGO activity launched (Rank A by the letter) but the game \
             failed to initialize — native library load failure in logcat (see highlights above; \
             typically the ARM bridge not engaging for a dlopen, e.g. 'unexpected e_machine')",
            s.steps.join("\n")
        )
        .into())
    } else {
        Err(format!(
            "{}\nfgo-test NOT LAUNCHED: FGO not in foreground after launch/resume (see screendumps/logcat)",
            s.steps.join("\n")
        )
        .into())
    }
}
fn size_of(p: &Path) -> u64 {
    std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
}

/// Render a command line (binary + args) for display (used by `plan`).
/// An arg is double-quoted if it contains a space, or contains all of
/// `,`, `=`, and `:` (the usual `-drive`/`-netdev`/`-qmp` value shape).
pub fn render_command_line(binary: &Path, args: &[String]) -> String {
    let mut parts = vec![binary.to_string_lossy().into_owned()];
    for a in args {
        if a.contains(' ') || a.contains(',') && a.contains('=') && a.contains(':') {
            parts.push(format!("\"{a}\""));
        } else {
            parts.push(a.clone());
        }
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::QemuConfig;
    use std::path::PathBuf;

    #[test]
    fn bridge_wanted_defaults_and_overrides() {
        // Default (None): auto — windowed on, headless off.
        let mut cfg = QemuConfig::default();
        cfg.headless = false;
        assert!(super::bridge_wanted(&cfg), "windowed default => on");
        cfg.headless = true;
        assert!(!super::bridge_wanted(&cfg), "headless default => off");
        // Explicit flags win over the display mode.
        cfg.bridge = Some(true);
        cfg.headless = true;
        assert!(super::bridge_wanted(&cfg), "--bridge forces on");
        cfg.bridge = Some(false);
        cfg.headless = false;
        assert!(!super::bridge_wanted(&cfg), "--no-bridge forces off");
    }

    #[test]
    fn args_contain_accel_memory_and_qmp() {
        let cfg = QemuConfig::default();
        let args = cfg.build_args();
        let joined = args.join(" ");
        assert!(joined.contains("-accel whpx"), "args: {joined}");
        assert!(joined.contains("-m 6144"), "args: {joined}");
        assert!(joined.contains("-smp 4"), "args: {joined}");
        assert!(
            joined.contains("tcp:127.0.0.1:4444,server=on,wait=off"),
            "args: {joined}"
        );
        assert!(joined.contains("-display none"), "args: {joined}");
    }

    #[test]
    fn args_respect_custom_config() {
        let cfg = QemuConfig {
            accel: "kvm".to_string(),
            memory_mb: 8192,
            smp: 8,
            qmp_port: 5555,
            headless: false,
            ..QemuConfig::default()
        };
        let joined = cfg.build_args().join(" ");
        assert!(joined.contains("-accel kvm"), "args: {joined}");
        assert!(joined.contains("-m 8192"), "args: {joined}");
        assert!(joined.contains("-display sdl"), "args: {joined}");
        assert!(joined.contains(":5555"), "args: {joined}");
    }

    #[test]
    fn args_usb_tablet_flag_adds_xhci_and_tablet_windowed_only() {
        let cfg = QemuConfig {
            headless: false,
            usb_tablet: true,
            ..QemuConfig::default()
        };
        let joined = cfg.build_args().join(" ");
        assert!(joined.contains("-device qemu-xhci"), "args: {joined}");
        assert!(joined.contains("-device usb-tablet"), "args: {joined}");

        let headless = QemuConfig {
            headless: true,
            usb_tablet: true,
            ..QemuConfig::default()
        };
        let joined_h = headless.build_args().join(" ");
        assert!(!joined_h.contains("usb-tablet"), "args: {joined_h}");
        assert!(!joined_h.contains("qemu-xhci"), "args: {joined_h}");
    }

    #[test]
    fn args_respect_sdl_grab_off() {
        // --no-grab is now a deprecated no-op: the same plain
        // `-display sdl` shape as grab mode (click-to-grab,
        // Ctrl+Alt+G release, relative PS/2 mouse — clicks reach the
        // guest as taps). Both seamless-cursor variants are broken in
        // QEMU 11.1/11.2 Windows builds: the usb-tablet soft-grab
        // drops BUTTON events for absolute devices (live-proven
        // 2026-12-12: motion reached the guest, zero button events),
        // and show-cursor=on + click-to-grab kills button delivery
        // too (same day: BTN_MOUSE never arrived with show-cursor;
        // without it, click 1 grabs and click 2+ arrive as taps).
        let cfg = QemuConfig {
            headless: false,
            sdl_grab: false,
            ..QemuConfig::default()
        };
        let joined = cfg.build_args().join(" ");
        assert!(joined.contains("-display sdl "), "args: {joined}");
        assert!(!joined.contains("show-cursor"), "args: {joined}");
        assert!(
            !joined.contains("usb-tablet") && !joined.contains("qemu-xhci"),
            "args: {joined}"
        );
        let grabbed = QemuConfig {
            headless: false,
            ..QemuConfig::default()
        };
        let joined_on = grabbed.build_args().join(" ");
        assert!(
            joined_on.contains("-display sdl -qmp"),
            "args: {joined_on}"
        );
        assert!(
            !joined_on.contains("usb-tablet") && !joined_on.contains("qemu-xhci"),
            "args: {joined_on}"
        );
    }

    #[test]
    fn args_default_has_no_vga_override() {
        // Default (vga_device=None): no `-vga` at all, QEMU's default
        // std VGA applies, exactly as before this plumbing existed.
        let joined = QemuConfig::default().build_args().join(" ");
        assert!(!joined.contains("-vga"), "args: {joined}");
        assert!(!joined.contains("virtio-vga-gl"), "args: {joined}");
    }

    #[test]
    fn args_vga_gl_headless_uses_egl_headless() {
        // --vga-device virtio-vga-gl WITHOUT --window: automatic
        // -display egl-headless,gl=on (headless but GL-capable).
        // `-display none` would fail virtio-gpu-gl realize.
        let cfg = QemuConfig {
            vga_device: Some("virtio-vga-gl".to_string()),
            ..QemuConfig::default()
        };
        let joined = cfg.build_args().join(" ");
        assert!(joined.contains("-vga none"), "args: {joined}");
        assert!(joined.contains("-device virtio-vga-gl"), "args: {joined}");
        assert!(
            joined.contains("-display egl-headless,gl=on"),
            "args: {joined}"
        );
        assert!(!joined.contains("-display none"), "args: {joined}");
        assert!(!joined.contains("sdl"), "args: {joined}");
        // No Linux-only render node is ever emitted.
        assert!(!joined.contains("rendernode"), "args: {joined}");
        assert!(!joined.contains("/dev/dri"), "args: {joined}");
    }

    #[test]
    fn args_vnc_screendump_listener_only_for_headless_gl() {
        // Headless GL (egl-headless shape): automatic -vnc listener
        // on qmp_port + 1, alongside (never instead of) egl-headless.
        let cfg = QemuConfig {
            vga_device: Some("virtio-vga-gl".to_string()),
            ..QemuConfig::default()
        };
        let joined = cfg.build_args().join(" ");
        assert!(joined.contains("-vnc 127.0.0.1:4445"), "args: {joined}");
        assert!(
            joined.contains("-display egl-headless,gl=on"),
            "args: {joined}"
        );
        // Explicit port wins over the automatic derivation.
        let cfg = QemuConfig {
            vga_device: Some("virtio-vga-gl".to_string()),
            vnc_port: Some(5901),
            ..QemuConfig::default()
        };
        let joined = cfg.build_args().join(" ");
        assert!(joined.contains("-vnc 127.0.0.1:5901"), "args: {joined}");
        // Some(0) disables the listener entirely.
        let cfg = QemuConfig {
            vga_device: Some("virtio-vga-gl".to_string()),
            vnc_port: Some(0),
            ..QemuConfig::default()
        };
        let joined = cfg.build_args().join(" ");
        assert!(!joined.contains("-vnc"), "args: {joined}");
        // Automatic bump skips this config's own adb port (4445 here).
        let cfg = QemuConfig {
            vga_device: Some("virtio-vga-gl".to_string()),
            adb_hostfwd_port: Some(4445),
            ..QemuConfig::default()
        };
        assert_eq!(cfg.vnc_screendump_port(), Some(4446));
        // Non-GL headless and windowed GL never emit -vnc: only the
        // egl-headless shadow surface feeds a VNC client real pixels.
        for cfg in [
            QemuConfig {
                vga_device: Some("virtio-vga".to_string()),
                ..QemuConfig::default()
            },
            QemuConfig {
                headless: false,
                vga_device: Some("virtio-vga-gl".to_string()),
                ..QemuConfig::default()
            },
            QemuConfig::default(),
        ] {
            let joined = cfg.build_args().join(" ");
            assert!(!joined.contains("-vnc"), "args: {joined}");
            assert_eq!(cfg.vnc_screendump_port(), None);
        }
    }

    #[test]
    fn args_vga_non_gl_headless_stays_display_none() {
        let cfg = QemuConfig {
            vga_device: Some("virtio-vga".to_string()),
            ..QemuConfig::default()
        };
        let joined = cfg.build_args().join(" ");
        assert!(joined.contains("-vga none"), "args: {joined}");
        assert!(joined.contains("-device virtio-vga"), "args: {joined}");
        assert!(joined.contains("-display none"), "args: {joined}");
        assert!(!joined.contains("egl-headless"), "args: {joined}");
    }

    #[test]
    fn args_vga_gl_headless_no_grab_stays_egl_headless() {
        // --no-grab is an SDL-window concept: headless GL keeps
        // the plain egl-headless shape (no show-cursor, and the
        // usb-tablet stays gated on !headless).
        let cfg = QemuConfig {
            headless: true,
            sdl_grab: false,
            vga_device: Some("virtio-vga-gl".to_string()),
            ..QemuConfig::default()
        };
        let joined = cfg.build_args().join(" ");
        assert!(
            joined.contains("-display egl-headless,gl=on"),
            "args: {joined}"
        );
        assert!(!joined.contains("show-cursor"), "args: {joined}");
        assert!(!joined.contains("sdl"), "args: {joined}");
        assert!(!joined.contains("usb-tablet"), "args: {joined}");
        assert!(!joined.contains("qemu-xhci"), "args: {joined}");
    }

    #[test]
    fn args_vga_gl_windowed_enables_sdl_gl() {
        let cfg = QemuConfig {
            headless: false,
            vga_device: Some("virtio-vga-gl".to_string()),
            ..QemuConfig::default()
        };
        let joined = cfg.build_args().join(" ");
        assert!(joined.contains("-display sdl,gl=on"), "args: {joined}");
        assert!(joined.contains("-vga none"), "args: {joined}");
        assert!(joined.contains("-device virtio-vga-gl"), "args: {joined}");
    }

    #[test]
    fn args_vga_gl_windowed_no_grab_is_plain_gl_shape() {
        // --no-grab no longer adds show-cursor=on (button events die
        // with it in QEMU 11.1/11.2 Windows builds — live-proven
        // 2026-12-12); the GL windowed shape is identical either way.
        let cfg = QemuConfig {
            headless: false,
            sdl_grab: false,
            vga_device: Some("virtio-vga-gl".to_string()),
            ..QemuConfig::default()
        };
        let joined = cfg.build_args().join(" ");
        assert!(joined.contains("-display sdl,gl=on "), "args: {joined}");
        assert!(!joined.contains("show-cursor"), "args: {joined}");
    }

    #[test]
    fn args_include_guest_boot_when_configured() {
        let cfg = QemuConfig {
            kernel: Some(PathBuf::from("images/vmlinuz-virt")),
            initrd: Some(PathBuf::from("images/initramfs-busybox.cpio.gz")),
            append: Some("console=ttyS0 panic=-1".to_string()),
            serial_log: Some(PathBuf::from("images/linux-boot.log")),
            no_reboot: true,
            ..QemuConfig::default()
        };
        let joined = cfg.build_args().join(" ");
        assert!(joined.contains("-kernel images/vmlinuz-virt"), "args: {joined}");
        assert!(
            joined.contains("-initrd images/initramfs-busybox.cpio.gz"),
            "args: {joined}"
        );
        assert!(
            joined.contains("-append \"console=ttyS0 panic=-1\"") || joined.contains("-append console=ttyS0 panic=-1"),
            "args: {joined}"
        );
        assert!(
            joined.contains("file:images/linux-boot.log"),
            "args: {joined}"
        );
        assert!(joined.contains("-no-reboot"), "args: {joined}");
        // And the plain default (smoke) config must not grow guest args.
        let plain = QemuConfig::default().build_args().join(" ");
        assert!(!plain.contains("-kernel"), "args: {plain}");
        assert!(!plain.contains("-serial"), "args: {plain}");
        assert!(!plain.contains("-no-reboot"), "args: {plain}");
        assert!(!plain.contains("-cdrom"), "args: {plain}");
        assert!(!plain.contains("-drive"), "args: {plain}");
        assert!(!plain.contains("-netdev"), "args: {plain}");
        assert!(!plain.contains("-loadvm"), "args: {plain}");
    }

    #[test]
    fn args_include_android_devices_when_configured() {
        let cfg = QemuConfig {
            machine: Some("q35".to_string()),
            cpu: Some("max".to_string()),
            serial_log: Some(PathBuf::from("images/android-boot.log")),
            serial_socket_port: Some(7777),
            cdrom: Some(PathBuf::from("images/android-x86_64-9.0-r2.iso")),
            disk: Some(PathBuf::from("images/android-data.qcow2")),
            adb_hostfwd_port: Some(5555),
            net_device: Some("virtio-net-pci".to_string()),
            audio_device: Some("intel-hda".to_string()),
            ..QemuConfig::default()
        };
        let joined = cfg.build_args().join(" ");
        assert!(joined.contains("-audiodev none,id=snd0"), "args: {joined}");
        assert!(joined.contains("-device intel-hda,id=hda0"), "args: {joined}");
        assert!(joined.contains("-device hda-duplex,bus=hda0.0,audiodev=snd0"), "args: {joined}");
        assert!(joined.contains("-M q35"), "args: {joined}");
        assert!(joined.contains("-cpu max"), "args: {joined}");
        assert!(
            joined.contains("file=images/android-x86_64-9.0-r2.iso,media=cdrom,if=ide,index=2"),
            "args: {joined}"
        );
        assert!(
            joined.contains("file=images/android-data.qcow2,if=ide,index=0,format=qcow2"),
            "args: {joined}"
        );
        assert!(
            joined.contains("hostfwd=tcp::5555-10.0.2.15:5555"),
            "args: {joined}"
        );
        assert!(joined.contains("virtio-net-pci,netdev=n0"), "args: {joined}");
        // Socket serial supersedes file serial when both are configured.
        assert!(
            joined.contains("socket,id=ser0,host=127.0.0.1,port=7777,server=on,wait=off"),
            "args: {joined}"
        );
        assert!(joined.contains("-serial chardev:ser0"), "args: {joined}");
        assert!(!joined.contains("file:images/android-boot.log"), "args: {joined}");
    }

    #[test]
    fn args_include_loadvm_when_configured() {
        let cfg = QemuConfig {
            loadvm: Some("bliss16-tcg-max-smp4-8192".to_string()),
            // snapshot_after_boot is a supervisor-side hook, not a QEMU arg.
            snapshot_after_boot: Some("bliss16-tcg-max-smp4-8192".to_string()),
            // snapshot_before_shutdown likewise must not emit any QEMU arg.
            snapshot_before_shutdown: Some("bliss16-before-shutdown".to_string()),
            // skip_install is supervisor-side (fgo-test resume mode) only.
            skip_install: true,
            // no_reinstall likewise (fgo-test install skip) only.
            no_reinstall: true,
            // setprops / launch_unity_extra likewise (fgo-test
            // pre-launch hooks) only.
            setprops: vec!["debug.example=1".to_string()],
            launch_unity_extra: Some("unity-extra-sentinel".to_string()),
            ..QemuConfig::default()
        };
        let joined = cfg.build_args().join(" ");
        assert!(
            joined.contains("-loadvm bliss16-tcg-max-smp4-8192"),
            "args: {joined}"
        );
        assert!(
            !joined.contains("bliss16-before-shutdown"),
            "snapshot_before_shutdown must not emit a QEMU arg: {joined}"
        );
        assert!(
            !joined.contains("snapshot-before-shutdown"),
            "snapshot_before_shutdown must not emit a QEMU arg: {joined}"
        );
        assert!(
            !joined.contains("skip-install") && !joined.contains("skip_install"),
            "skip_install must not emit a QEMU arg: {joined}"
        );
        assert!(
            !joined.contains("no-reinstall") && !joined.contains("no_reinstall"),
            "no_reinstall must not emit a QEMU arg: {joined}"
        );
        assert!(
            !joined.contains("debug.example") && !joined.contains("setprop"),
            "setprops must not emit a QEMU arg: {joined}"
        );
        assert!(
            !joined.contains("unity-extra-sentinel")
                && !joined.contains("launch_unity_extra")
                && !joined.contains("launch-unity-extra"),
            "launch_unity_extra must not emit a QEMU arg: {joined}"
        );
    }

    #[test]
    fn no_window_creation_flags_match_platform() {
        // CREATE_NO_WINDOW (0x0800_0000) on Windows so spawned
        // console-subsystem children (qemu-system) get no console
        // window of their own next to the SDL window; 0 elsewhere.
        let flags = super::no_window_creation_flags();
        if cfg!(windows) {
            assert_eq!(flags, 0x0800_0000, "CREATE_NO_WINDOW");
        } else {
            assert_eq!(flags, 0);
        }
    }

    #[test]
    fn ext_superblock_magic_detection() {
        use super::sector_has_ext_magic;
        let mut sector = vec![0u8; 512];
        assert!(!sector_has_ext_magic(&sector));
        sector[56] = 0x53;
        sector[57] = 0xEF;
        assert!(sector_has_ext_magic(&sector));
        // Reversed bytes are not the magic.
        let mut bad = vec![0u8; 512];
        bad[56] = 0xEF;
        bad[57] = 0x53;
        assert!(!sector_has_ext_magic(&bad));
        assert!(!sector_has_ext_magic(&[0u8; 10]));
    }

    #[test]
    fn has_fatal_game_signature_matches_crash_needles() {
        use super::has_fatal_game_signature;
        // libc fatal-signal line (native crash).
        assert!(has_fatal_game_signature(
            "01-01 00:00:01.000  1234  5678 F libc : Fatal signal 11 (SIGSEGV), code 1 (SEGV_MAPERR), fault addr 0x0 in tid 5678 (UnityMain), pid 1234 (com.aniplex.fategrandorder)"
        ));
        // WHPX SIGILL at ConvertF16F32 (Bliss16).
        assert!(has_fatal_game_signature(
            "01-01 00:00:01.000  1234  5678 F libc : Cannot process signal 4 (SIGILL) in tid 5678 (UnityMain)"
        ));
        // Bliss15 title-load malloc failure.
        assert!(has_fatal_game_signature(
            "01-01 00:00:01.000  1234  5678 E art : malloc(16777240) failed"
        ));
        // C++ allocation failure aborting the process.
        assert!(has_fatal_game_signature(
            "01-01 00:00:01.000  1234  5678 F libc : terminate called after throwing an instance of 'std::bad_alloc'"
        ));
        // Tombstone marker as emitted in crash-buffer dumps.
        assert!(has_fatal_game_signature(
            "01-01 00:00:01.000  1234  5678 I DEBUG : tombstone_00 written for pid 1234"
        ));
    }

    #[test]
    fn has_fatal_game_signature_rejects_benign_lines() {
        use super::has_fatal_game_signature;
        assert!(!has_fatal_game_signature(""));
        // Normal Unity startup / splash lines.
        assert!(!has_fatal_game_signature(
            "01-01 00:00:01.000  1234  5678 I Unity : SystemInfo CPU = x86_64, RAM = 8192 MB"
        ));
        assert!(!has_fatal_game_signature(
            "01-01 00:00:01.000  1234  5678 I Unity : ApplicationInfo com.aniplex.fategrandorder version 2.0.0"
        ));
        // "signal" as an ordinary word, not a fatal-signal report.
        assert!(!has_fatal_game_signature(
            "01-01 00:00:01.000  1234  5678 I libc : signal handler registered for SIGCHLD"
        ));
        assert!(!has_fatal_game_signature(
            "01-01 00:00:01.000  1234  5678 I ActivityManager : ProcessRecord designated as persistent"
        ));
        // malloc( without failure, and failure without malloc(.
        assert!(!has_fatal_game_signature(
            "01-01 00:00:01.000  1234  5678 D Unity : malloc(4096) requested for asset bundle"
        ));
        assert!(!has_fatal_game_signature(
            "01-01 00:00:01.000  1234  5678 E Unity : failed to load asset bundle"
        ));
        // Ordinary allocation chatter, no bad_alloc.
        assert!(!has_fatal_game_signature(
            "01-01 00:00:01.000  1234  5678 I Unity : allocation tracking enabled"
        ));
        // Multi-line benign dump: both halves present but on different
        // lines, so the same-line malloc+failed rule must not fire.
        assert!(!has_fatal_game_signature(
            "I Unity : malloc(4096) requested\nE Unity : download failed, retrying"
        ));
    }

    #[test]
    fn new_tombstone_detection_ignores_baseline() {
        use super::has_new_tombstone;
        let baseline = "tombstone_00\n";
        // Stale tombstone from a previous run: in baseline, no trigger.
        assert!(!has_new_tombstone("5459\ntombstone_00\n", baseline));
        // A new tombstone file not in the baseline triggers.
        assert!(has_new_tombstone("tombstone_01\n", baseline));
        assert!(has_new_tombstone("tombstone_00\n", ""));
        // Logcat lines merely mentioning tombstone contain spaces and
        // never count as a new tombstone filename.
        assert!(!has_new_tombstone(
            "12-11 20:00:00.000  1234  5678 F DEBUG : tombstone_00 written",
            ""
        ));
        assert!(!has_new_tombstone("", baseline));
    }

    fn presence_obs(
        foreground_fgo: bool,
        pids: &[u32],
        tracked_main_alive: Option<bool>,
    ) -> super::PresenceObs {
        super::PresenceObs {
            unknown: false,
            foreground_fgo,
            pids: pids.to_vec(),
            tracked_main_alive,
        }
    }

    #[test]
    fn presence_pre_foreground_empties_never_trigger() {
        use super::GamePresenceTracker;
        let mut t = GamePresenceTracker::new(false);
        // Launch transition: pidof empty and no foreground yet must
        // never count, however many polls pass.
        for _ in 0..5 {
            assert!(!t.observe(&presence_obs(false, &[], None)));
        }
        assert!(!t.seen_foreground_fgo);
        assert_eq!(t.missing_polls, 0);
        assert_eq!(t.main_pid, None);
    }

    #[test]
    fn presence_gone_after_foreground_triggers_at_third_poll() {
        use super::GamePresenceTracker;
        let mut t = GamePresenceTracker::new(false);
        // First foreground observation adopts the main pid (first token).
        assert!(!t.observe(&presence_obs(true, &[100], None)));
        assert!(t.seen_foreground_fgo);
        assert_eq!(t.main_pid, Some(100));
        // Tombstone-less death: foreground flips away, pidof empties.
        assert!(!t.observe(&presence_obs(false, &[], Some(false))));
        assert!(!t.observe(&presence_obs(false, &[], Some(false))));
        assert!(t.observe(&presence_obs(false, &[], Some(false))));
        assert_eq!(t.missing_polls, 3);
    }

    #[test]
    fn presence_service_pid_only_after_main_death_triggers() {
        use super::GamePresenceTracker;
        let mut t = GamePresenceTracker::new(false);
        assert!(!t.observe(&presence_obs(true, &[100, 4244], None)));
        assert_eq!(t.main_pid, Some(100));
        // R5/R6 pattern: main 100 dead, service 4244 respawns/remains,
        // so pidof is never empty - the tracked-main check still fires.
        for _ in 0..2 {
            assert!(!t.observe(&presence_obs(false, &[4244], Some(false))));
        }
        assert!(t.observe(&presence_obs(false, &[4244], Some(false))));
    }

    #[test]
    fn presence_restart_flap_resets_and_readopts() {
        use super::GamePresenceTracker;
        let mut t = GamePresenceTracker::new(false);
        assert!(!t.observe(&presence_obs(true, &[100], None)));
        assert!(!t.observe(&presence_obs(false, &[], Some(false))));
        assert!(!t.observe(&presence_obs(false, &[], Some(false))));
        // System relaunches the activity under a new pid inside the
        // grace window: foreground returns, old /proc is gone, new
        // first token is adopted and the miss count resets.
        assert!(!t.observe(&presence_obs(true, &[200], Some(false))));
        assert_eq!(t.main_pid, Some(200));
        assert_eq!(t.missing_polls, 0);
        // Two further misses are below the trigger threshold again.
        assert!(!t.observe(&presence_obs(false, &[], Some(false))));
        assert!(!t.observe(&presence_obs(false, &[], Some(false))));
    }

    #[test]
    fn presence_backgrounded_alive_main_never_triggers() {
        use super::GamePresenceTracker;
        let mut t = GamePresenceTracker::new(false);
        assert!(!t.observe(&presence_obs(true, &[100], None)));
        // Foreground elsewhere (dialog/home) but the tracked main pid
        // is alive: not missing, however long it lasts.
        for _ in 0..5 {
            assert!(!t.observe(&presence_obs(false, &[100, 4244], Some(true))));
        }
        assert_eq!(t.missing_polls, 0);
    }

    #[test]
    fn presence_unknown_poll_holds_counter() {
        use super::GamePresenceTracker;
        let mut t = GamePresenceTracker::new(false);
        assert!(!t.observe(&presence_obs(true, &[100], None)));
        assert!(!t.observe(&presence_obs(false, &[], Some(false))));
        assert!(!t.observe(&presence_obs(false, &[], Some(false))));
        // adb hiccup: no evidence either way, counter neither resets
        // nor advances, and it can never trigger by itself.
        assert!(!t.observe(&super::PresenceObs::unknown()));
        assert_eq!(t.missing_polls, 2);
        assert!(t.observe(&presence_obs(false, &[], Some(false))));
    }

    #[test]
    fn presence_unadopted_main_requires_empty_pidof() {
        use super::GamePresenceTracker;
        // Seeded seen-foreground (e.g. from the 20 s focus query) but
        // no main pid ever adopted: a service-only pidof is inert
        // (fail-safe to the old no-early-exit behavior)...
        let mut t = GamePresenceTracker::new(true);
        for _ in 0..4 {
            assert!(!t.observe(&presence_obs(false, &[4244], None)));
        }
        assert_eq!(t.missing_polls, 0);
        // ...while a fully empty pidof still counts toward the exit.
        let mut t = GamePresenceTracker::new(true);
        assert!(!t.observe(&presence_obs(false, &[], None)));
        assert!(!t.observe(&presence_obs(false, &[], None)));
        assert!(t.observe(&presence_obs(false, &[], None)));
    }

    #[test]
    fn parse_presence_poll_sections() {
        use super::parse_presence_poll;
        let alive = parse_presence_poll(
            "ZS-PID-BEGIN\n4244 100\nZS-FG-BEGIN\n  topResumedActivity=ActivityRecord{abc u0 com.aniplex.fategrandorder/jp.delightworks.Fgo.player.AndroidPlugin t1}\nZS-PROC-BEGIN\nALIVE\n",
        );
        assert!(!alive.unknown);
        assert!(alive.foreground_fgo);
        assert_eq!(alive.pids, vec![4244, 100]);
        assert_eq!(alive.tracked_main_alive, Some(true));
        let gone = parse_presence_poll(
            "ZS-PID-BEGIN\nZS-FG-BEGIN\n  mCurrentFocus=Window{def u0 com.android.launcher3/.Launcher}\nZS-PROC-BEGIN\nGONE\n",
        );
        assert!(!gone.unknown);
        assert!(!gone.foreground_fgo);
        assert!(gone.pids.is_empty());
        assert_eq!(gone.tracked_main_alive, Some(false));
        // Shell-failure text without markers is unknown, not evidence.
        assert!(parse_presence_poll("error: device offline").unknown);
        assert!(parse_presence_poll("").unknown);
    }

    #[test]
    fn ram_guard_verdict_table() {
        use super::{ram_guard_verdict, RamGuardVerdict};
        // (available_mb, guest_mb, margin_mb, strict, expected)
        let cases = [
            // Comfortable headroom: ok in both modes (32 GiB host, 8 GiB guest).
            (20000, 8192, 4096, false, RamGuardVerdict::Ok),
            (20000, 8192, 4096, true, RamGuardVerdict::Ok),
            // Exactly guest + margin passes (comparison is strictly `<`).
            (12288, 8192, 4096, false, RamGuardVerdict::Ok),
            (12288, 8192, 4096, true, RamGuardVerdict::Ok),
            // One MiB below: warn-only vs strict refuse.
            (12287, 8192, 4096, false, RamGuardVerdict::Warn),
            (12287, 8192, 4096, true, RamGuardVerdict::Refuse),
            // No available RAM at all.
            (0, 8192, 4096, false, RamGuardVerdict::Warn),
            (0, 8192, 4096, true, RamGuardVerdict::Refuse),
            // Zero margin (`--ram-guard-gb 0`): only the guest itself must fit.
            (8192, 8192, 0, true, RamGuardVerdict::Ok),
            (8191, 8192, 0, true, RamGuardVerdict::Refuse),
            (8191, 8192, 0, false, RamGuardVerdict::Warn),
            // Degenerate zero guest/margin.
            (0, 0, 0, false, RamGuardVerdict::Ok),
            (0, 0, 0, true, RamGuardVerdict::Ok),
            // Absurd margin saturates instead of overflowing (debug builds
            // panic on overflow; saturating_add must not).
            (u64::MAX - 1, 8192, u64::MAX, true, RamGuardVerdict::Refuse),
            (u64::MAX, 8192, u64::MAX, false, RamGuardVerdict::Ok),
        ];
        for (available, guest, margin, strict, expected) in cases {
            assert_eq!(
                ram_guard_verdict(available, guest, margin, strict),
                expected,
                "available={available} guest={guest} margin={margin} strict={strict}"
            );
        }
    }

    #[test]
    fn ram_guard_warns_by_default_and_refuses_when_strict() {
        use super::{ram_guard_check, HostRam};
        let host = Some(HostRam {
            total_mb: 32768,
            available_mb: 10000,
            commit_available_mb: None,
        });
        // Default (ram_guard_gb=None): warn-only with the 4 GiB margin
        // (10000 < 8192 + 4096): info + WARNING steps, spawn allowed.
        let cfg = QemuConfig {
            memory_mb: 8192,
            ..QemuConfig::default()
        };
        let mut steps = Vec::new();
        let verdict = ram_guard_check(&cfg, host, &mut steps);
        assert!(verdict.is_ok(), "warn-only must not refuse: {verdict:?}");
        assert_eq!(steps.len(), 2, "steps: {steps:?}");
        assert!(
            steps[0].contains("host RAM: total 32.0 GiB, physical free 9.8 GiB; guest 8192 MiB"),
            "info step: {}",
            steps[0]
        );
        assert!(
            steps[1].contains("WARNING: host available RAM"),
            "warning step: {}",
            steps[1]
        );
        assert!(
            steps[1].contains("may pressure other applications"),
            "warning step: {}",
            steps[1]
        );
        // Strict (--ram-guard-gb 4): same numbers refuse; the info step is
        // already pushed so callers can join steps + refusal as evidence.
        let cfg = QemuConfig {
            memory_mb: 8192,
            ram_guard_gb: Some(4),
            ..QemuConfig::default()
        };
        let mut steps = Vec::new();
        let refusal = ram_guard_check(&cfg, host, &mut steps).expect_err("strict must refuse");
        assert!(
            refusal.contains("refusing to spawn QEMU"),
            "refusal: {refusal}"
        );
        assert!(refusal.contains("--ram-guard-gb 4"), "refusal: {refusal}");
        assert_eq!(steps.len(), 1, "info step precedes refusal: {steps:?}");
        assert!(steps[0].starts_with("host RAM:"), "info step: {}", steps[0]);
    }

    #[test]
    fn ram_guard_passes_at_exact_threshold_and_when_unknown() {
        use super::{ram_guard_check, HostRam};
        // Exactly guest + strict margin (8192 + 4096): allowed, info step only.
        let cfg = QemuConfig {
            memory_mb: 8192,
            ram_guard_gb: Some(4),
            ..QemuConfig::default()
        };
        let host = Some(HostRam {
            total_mb: 32768,
            available_mb: 12288,
            commit_available_mb: None,
        });
        let mut steps = Vec::new();
        assert!(ram_guard_check(&cfg, host, &mut steps).is_ok());
        assert_eq!(steps.len(), 1, "steps: {steps:?}");
        assert!(!steps[0].contains("WARNING"), "steps: {steps:?}");
        // Unknown host RAM (sysinfo reported nothing): fail open with a
        // note, even in strict mode with an absurd margin.
        let cfg = QemuConfig {
            memory_mb: 8192,
            ram_guard_gb: Some(1000000),
            ..QemuConfig::default()
        };
        let mut steps = Vec::new();
        assert!(ram_guard_check(&cfg, None, &mut steps).is_ok());
        assert_eq!(steps.len(), 1, "steps: {steps:?}");
        assert!(steps[0].contains("RAM guard skipped"), "steps: {steps:?}");
    }

    #[test]
    fn ram_guard_commit_bound_reproduces_pc_ram_failure() {
        use super::{ram_guard_check, HostRam};
        // The repro: 2.6 GiB physical free but only 1.6 GiB commit free.
        // A 2048 MiB guest passes a physical-only view but QEMU's
        // allocation dies at the commit ceiling ("cannot set up guest
        // memory 'pc.ram'"). Commit is the spawn constraint: strict
        // refuses on it and the info line names both figures.
        let host = Some(HostRam {
            total_mb: 32768,
            available_mb: 2600,
            commit_available_mb: Some(1600),
        });
        let cfg = QemuConfig {
            memory_mb: 2048,
            ram_guard_gb: Some(0),
            ..QemuConfig::default()
        };
        let mut steps = Vec::new();
        let refusal = ram_guard_check(&cfg, host, &mut steps).expect_err("commit-bound must refuse");
        assert!(refusal.contains("refusing to spawn QEMU"), "refusal: {refusal}");
        assert!(
            refusal.contains("host commit free (1600 MiB)"),
            "refusal: {refusal}"
        );
        assert_eq!(steps.len(), 1, "info step precedes refusal: {steps:?}");
        assert!(
            steps[0].contains("physical free 2.5 GiB, commit free 1.6 GiB"),
            "info step: {}",
            steps[0]
        );
        // Warn-only mode: same numbers warn (not refuse), naming commit.
        let cfg = QemuConfig {
            memory_mb: 2048,
            ..QemuConfig::default()
        };
        let mut steps = Vec::new();
        assert!(ram_guard_check(&cfg, host, &mut steps).is_ok());
        assert!(steps[0].contains("commit free 1.6 GiB"), "info step: {}", steps[0]);
        assert!(
            steps[1].contains("WARNING: host commit free"),
            "warning step: {}",
            steps[1]
        );
    }

    #[test]
    fn ram_guard_physical_tight_commit_ample_is_advisory_not_refusal() {
        use super::{ram_guard_check, HostRam};
        // The pagefile-backed case (E:\pagefile.sys 32 GiB): physical
        // free below guest+margin, commit ample. The guest spawns fine
        // and its RAM pages — a NOTE says so; neither warn-only nor
        // strict refuses, and no WARNING fires.
        let host = Some(HostRam {
            total_mb: 32768,
            available_mb: 1900,
            commit_available_mb: Some(50000),
        });
        let cfg = QemuConfig {
            memory_mb: 3072,
            ..QemuConfig::default()
        };
        let mut steps = Vec::new();
        assert!(ram_guard_check(&cfg, host, &mut steps).is_ok());
        assert_eq!(steps.len(), 2, "steps: {steps:?}");
        assert!(steps[1].contains("NOTE: host physical RAM free"), "note step: {}", steps[1]);
        assert!(steps[1].contains("pagefile"), "note step: {}", steps[1]);
        // Strict (--ram-guard-gb 0): commit 50000 ≥ guest 3072 + 0 →
        // still spawns; the NOTE is the only extra signal.
        let cfg = QemuConfig {
            memory_mb: 3072,
            ram_guard_gb: Some(0),
            ..QemuConfig::default()
        };
        let mut steps = Vec::new();
        assert!(ram_guard_check(&cfg, host, &mut steps).is_ok());
        assert_eq!(steps.len(), 2, "steps: {steps:?}");
        assert!(steps[1].contains("NOTE"), "note step: {}", steps[1]);
    }

    #[test]
    fn ram_guard_is_supervisor_only_no_qemu_arg() {
        // --ram-guard-gb never reaches the QEMU command line (like
        // skip_install/setprops): build_args is byte-identical.
        let cfg = QemuConfig {
            ram_guard_gb: Some(4),
            ..QemuConfig::default()
        };
        let joined = cfg.build_args().join(" ");
        assert_eq!(joined, QemuConfig::default().build_args().join(" "));
        assert!(
            !joined.contains("ram-guard") && !joined.contains("ram_guard"),
            "args: {joined}"
        );
    }

    #[test]
    fn no_drive_taps_predicate_and_hold_open_default() {
        use super::should_skip_drive_taps;
        assert!(!should_skip_drive_taps(&QemuConfig::default()));
        assert!(!QemuConfig::default().hold_open);
        let cfg = QemuConfig {
            no_drive_taps: true,
            hold_open: true,
            ..QemuConfig::default()
        };
        assert!(should_skip_drive_taps(&cfg));
        assert!(cfg.hold_open);
        // Supervisor-side only: the QEMU command line is byte-identical.
        let joined = cfg.build_args().join(" ");
        assert_eq!(joined, QemuConfig::default().build_args().join(" "));
    }

    #[test]
    fn hold_open_stop_file_check() {
        use super::hold_open_stop_requested;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "zero-sail-hold-open-stop-{}-{nanos}.STOP",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        assert!(!hold_open_stop_requested(&path));
        std::fs::write(&path, "").expect("create STOP sentinel");
        assert!(hold_open_stop_requested(&path));
        let _ = std::fs::remove_file(&path);
        assert!(!hold_open_stop_requested(&path));
    }
}
