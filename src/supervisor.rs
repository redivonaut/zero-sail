//! QEMU supervisor: locate QEMU, build its command line, spawn it, and
//! drive it over QMP. The `smoke` subcommand proves QEMU itself starts;
//! `boot-linux` (Phase 2a) proves guest code actually executes by booting
//! a tiny kernel+initramfs and checking its serial log for a sentinel;
//! `boot-android` (Phase 2b) boots an Android-x86 live image via direct
//! kernel boot and verifies it through adb + a QMP screendump.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct QemuConfig {
    pub accel: String,
    pub memory_mb: u32,
    pub smp: u32,
    pub qmp_port: u16,
    pub headless: bool,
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
    /// IDE hard disk (qcow2). Auto-created by run_android_boot if missing.
    pub disk: Option<PathBuf>,
    /// If set, user-mode networking with hostfwd tcp::<port>-:5555 so the
    /// host can `adb connect 127.0.0.1:<port>`.
    pub adb_hostfwd_port: Option<u16>,
    /// NIC device model for the user netdev (default virtio-net-pci).
    pub net_device: Option<String>,
}

impl Default for QemuConfig {
    fn default() -> Self {
        Self {
            accel: "whpx".to_string(),
            memory_mb: 6144,
            smp: 4,
            qmp_port: 4444,
            headless: true,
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
        }
    }
}

impl QemuConfig {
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
            if self.headless { "none" } else { "sdl" }.to_string(),
            // QMP (QEMU Monitor Protocol) over localhost TCP — used
            // later for screendumps, status queries, and shutdown.
            // server=on,wait=off is the modern spelling of server,nowait.
            "-qmp".to_string(),
            format!("tcp:127.0.0.1:{},server=on,wait=off", self.qmp_port),
        ];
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
            args.push(format!("user,id=n0,hostfwd=tcp::{port}-:5555"));
            args.push("-device".to_string());
            let dev = self.net_device.as_deref().unwrap_or("virtio-net-pci");
            args.push(format!("{dev},netdev=n0"));
        }
        args
    }
}

#[derive(Debug, Clone)]
pub struct QemuInfo {
    pub path: PathBuf,
    pub version_line: String,
}

fn version_of(candidate: &Path) -> Option<String> {
    let out = Command::new(candidate).arg("--version").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines().next().map(|s| s.trim().to_string())
}

/// Locate qemu-system-x86_64: $ZERO_SAIL_QEMU (or legacy $FGO_EMU_QEMU),
/// then PATH, then common install dirs.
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

/// Spawn QEMU with the given config. Stdout/stderr are inherited so QEMU's
/// own errors (e.g. a WHPX failure) are visible in our console.
pub fn spawn_qemu(binary: &Path, cfg: &QemuConfig) -> std::io::Result<Child> {
    Command::new(binary).args(cfg.build_args()).spawn()
}

/// Minimal QMP (QEMU Monitor Protocol) client over TCP:
/// read greeting -> `qmp_capabilities` -> commands -> `quit`.
pub struct QmpClient {
    writer: TcpStream,
    reader: BufReader<TcpStream>,
    greeting: serde_json::Value,
}

impl QmpClient {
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
pub fn run_smoke(cfg: &QemuConfig) -> Result<String, Box<dyn std::error::Error>> {
    let info = locate_qemu()
        .ok_or("qemu-system-x86_64 not found (see `check-qemu` for install hints)")?;
    let mut steps = vec![format!(
        "launching {} (-accel {}, -m {} MiB, display {})",
        info.path.display(),
        cfg.accel,
        cfg.memory_mb,
        if cfg.headless { "none" } else { "sdl" }
    )];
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
fn run_with_timeout(
    cmd: &mut Command,
    timeout: Duration,
) -> Option<(std::process::ExitStatus, String)> {
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_status)) => {
                let out = child.wait_with_output().ok()?;
                let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
                text.push_str(&String::from_utf8_lossy(&out.stderr));
                return Some((out.status, text));
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(_) => return None,
        }
    }
}

/// Locate adb: $ZERO_SAIL_ADB (or legacy $FGO_EMU_ADB), then PATH, then the
/// winget Platform-Tools install.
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
    let img_name = if cfg!(windows) { "qemu-img.exe" } else { "qemu-img" };
    let sibling = qemu_binary
        .parent()
        .map(|p| p.join(img_name))
        .filter(|p| p.exists());
    let mut cmd = Command::new(sibling.unwrap_or_else(|| PathBuf::from(img_name)));
    cmd.args(["create", "-f", "qcow2"])
        .arg(disk)
        .arg(size);
    match run_with_timeout(&mut cmd, Duration::from_secs(30)) {
        Some((status, _)) if status.success() => Ok(()),
        Some((status, out)) => Err(format!("qemu-img create failed ({status}): {out}").into()),
        None => Err("qemu-img create timed out or could not start".into()),
    }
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
    "ip addr show",
    // Android-x86 presents the wired NIC as wifi_eth; netd flushes routes we
    // add manually (observed: ping works once, then "Network is
    // unreachable"). Countermeasure: WiFi stack OFF, static user-net address
    // (10.0.2.0/24 is fixed in QEMU slirp), and a background loop re-adding
    // the default route every 2s so hostfwd->guest replies usually have a
    // route. `ip rule`/table dumps are diagnostic evidence for the flush.
    "svc wifi disable",
    "sleep 2",
    "ip addr show",
    "ip rule show",
    "ip route show table all | head -60",
    "ip addr show wifi_eth | grep -q 'inet ' || ip addr add 10.0.2.15/24 dev wifi_eth",
    // Policy routing: fwmark-0 sockets look up legacy_system/legacy_network,
    // never main — routes must go into netd's own tables (1004 already holds
    // this interface's IPv6 routes). Errors are visible evidence if a table
    // name doesn't resolve.
    "for t in legacy_system legacy_network local_network 1004 main; do ip route add 10.0.2.0/24 dev wifi_eth table $t; ip route add default via 10.0.2.2 dev wifi_eth table $t; done",
    "ip route show table legacy_network",
    "ip route show table 1004",
    "setsid sh -c 'while true; do for t in legacy_system legacy_network local_network 1004 main; do ip route add 10.0.2.0/24 dev wifi_eth table $t 2>/dev/null; ip route add default via 10.0.2.2 dev wifi_eth table $t 2>/dev/null; done; sleep 3; done' </dev/null >/dev/null 2>&1 &",
    "sleep 3",
    "ip route show table legacy_network",
    "ping -c 3 -W 2 10.0.2.2",
    "ping -c 2 -W 2 8.8.8.8",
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

/// Phase 2b: boot the Android-x86 live image headlessly (direct -kernel
/// boot; ISO attached as CD-ROM for system.sfs; blank IDE disk created on
/// first run) and verify Android reached userspace by polling adb for
/// `sys.boot_completed=1` over the user-net hostfwd. A QMP screendump is
/// captured before shutdown either way. PASS (Ok) iff boot_completed==1;
/// otherwise the error carries the classification evidence (serial
/// highlights, screendump path, adb output).
pub fn run_android_boot(
    cfg: &QemuConfig,
    timeout: Duration,
    screendump: &Path,
) -> Result<String, Box<dyn std::error::Error>> {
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
            None => return Err(format!("boot-android requires a {label} path").into()),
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

    if let Some(disk) = cfg.disk.clone() {
        ensure_qcow2(&info.path, &disk, "16G")?;
        steps.push(format!("data disk: {} (16G qcow2, created if absent)", disk.display()));
    }

    let mut child = spawn_qemu(&info.path, &cfg)?;
    // Optional bidirectional serial link (socket mode): mirror to the log
    // file ourselves since QEMU isn't writing it in this mode.
    let mut serial_link: Option<SerialLink> = match cfg.serial_socket_port {
        Some(port) => SerialLink::connect(port, &mut child, &serial_log),
        None => None,
    };
    if cfg.serial_socket_port.is_some() && serial_link.is_none() {
        steps.push("WARNING: could not connect to serial socket; serial log may be empty".to_string());
    }
    let mut serial_diag_sent = false;
    let mut last_diag_sent: Option<Instant> = None;
    let mut diag_announced = false;
    let start = Instant::now();
    let deadline = start + timeout;

    // Poll adb for sys.boot_completed; Android-x86 silences printk in
    // normal mode, so adb (once Ethernet DHCP + adbd are up) is the signal.
    let adb = locate_adb();
    let adb_port = cfg.adb_hostfwd_port.unwrap_or(5555);
    let adb_addr = format!("127.0.0.1:{adb_port}");
    let mut boot_completed = false;
    let mut release = String::new();
    let mut model = String::new();
    let mut last_prop = String::new();
    if let Some(adb_bin) = &adb {
        let mut next_attempt = start + Duration::from_secs(15);
        while Instant::now() < deadline {
            let allow_diag = last_diag_sent
                .map(|t| t.elapsed() > Duration::from_secs(60))
                .unwrap_or(true);
            if serial_housekeeping(&mut serial_link, &mut serial_diag_sent, allow_diag) {
                last_diag_sent = Some(Instant::now());
                if !diag_announced {
                    steps.push("serial console prompt seen; typed diagnostic/adbd commands".to_string());
                    diag_announced = true;
                }
            }
            if let Ok(Some(status)) = child.try_wait() {
                steps.push(format!("QEMU exited early ({status})"));
                break;
            }
            if Instant::now() >= next_attempt {
                let _ = adb_run(adb_bin, &["connect", &adb_addr], Duration::from_secs(5));
                if let Some(prop) = adb_run(
                    adb_bin,
                    &["-s", &adb_addr, "shell", "getprop", "sys.boot_completed"],
                    Duration::from_secs(5),
                ) {
                    last_prop = prop.trim().to_string();
                    if last_prop == "1" {
                        boot_completed = true;
                        release = adb_run(
                            adb_bin,
                            &["-s", &adb_addr, "shell", "getprop", "ro.build.version.release"],
                            Duration::from_secs(5),
                        )
                        .map(|s| s.trim().to_string())
                        .unwrap_or_default();
                        model = adb_run(
                            adb_bin,
                            &["-s", &adb_addr, "shell", "getprop", "ro.product.model"],
                            Duration::from_secs(5),
                        )
                        .map(|s| s.trim().to_string())
                        .unwrap_or_default();
                        break;
                    }
                }
                next_attempt = Instant::now() + Duration::from_secs(10);
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    } else {
        steps.push("WARNING: adb not found; cannot poll boot_completed (install platform-tools)".to_string());
        // Still give the guest the full window before screendump/shutdown.
        while Instant::now() < deadline {
            let allow_diag = last_diag_sent
                .map(|t| t.elapsed() > Duration::from_secs(60))
                .unwrap_or(true);
            if serial_housekeeping(&mut serial_link, &mut serial_diag_sent, allow_diag) {
                last_diag_sent = Some(Instant::now());
                if !diag_announced {
                    steps.push("serial console prompt seen; typed diagnostic/adbd commands".to_string());
                    diag_announced = true;
                }
            }
            if let Ok(Some(status)) = child.try_wait() {
                steps.push(format!("QEMU exited early ({status})"));
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    let elapsed = start.elapsed().as_secs();

    // Final serial drain so command responses land in the log file.
    for _ in 0..3 {
        if let Some(link) = serial_link.as_mut() {
            link.drain();
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    if serial_diag_sent {
        steps.push("serial diagnostics were sent to the guest console shell (see serial log)".to_string());
    }

    // Screendump (PNG preferred, PPM fallback) + adb snapshot, before shutdown.
    let mut screendump_info = "not captured (QEMU not running)".to_string();
    let mut adb_devices = String::new();
    if let Ok(None) = child.try_wait() {
        if let Ok(mut qmp) = QmpClient::connect(cfg.qmp_port, &mut child) {
            let _ = qmp.execute("qmp_capabilities");
            let abs = if screendump.is_absolute() {
                screendump.to_path_buf()
            } else {
                std::env::current_dir()
                    .unwrap_or_else(|_| PathBuf::from("."))
                    .join(screendump)
            };
            match qmp.execute_with_args(
                "screendump",
                serde_json::json!({"filename": abs.display().to_string(), "format": "png"}),
            ) {
                Ok(_) => {
                    screendump_info = format!("{} ({} bytes)", abs.display(), size_of(&abs));
                }
                Err(e) => {
                    let ppm = abs.with_extension("ppm");
                    match qmp.execute_with_args(
                        "screendump",
                        serde_json::json!({"filename": ppm.display().to_string(), "format": "ppm"}),
                    ) {
                        Ok(_) => {
                            screendump_info =
                                format!("{} ({} bytes, PPM)", ppm.display(), size_of(&ppm));
                        }
                        Err(e2) => {
                            screendump_info = format!("failed: {e} / {e2}");
                        }
                    }
                }
            }
        }
        if let Some(adb_bin) = &adb {
            if let Some(out) = adb_run(adb_bin, &["devices"], Duration::from_secs(5)) {
                adb_devices = out.trim().to_string();
            }
        }
    }

    // Shutdown: ACPI powerdown first, then QMP quit, then kill.
    let mut exited = wait_for_exit(&mut child, Duration::from_secs(1));
    if exited.is_none() {
        if let Ok(mut qmp) = QmpClient::connect(cfg.qmp_port, &mut child) {
            let _ = qmp.execute("qmp_capabilities");
            let _ = qmp.execute("system_powerdown");
        }
        exited = wait_for_exit(&mut child, Duration::from_secs(10));
    }
    if exited.is_none() {
        let _ = try_qmp_quit(&cfg, &mut child);
        exited = wait_for_exit(&mut child, Duration::from_secs(5));
    }
    if exited.is_none() {
        let _ = child.kill();
        let _ = child.wait();
        steps.push("killed QEMU (no clean shutdown)".to_string());
    }

    let log = read_log(&serial_log);
    steps.push(format!(
        "waited {elapsed}s; sys.boot_completed='{}'{}",
        last_prop,
        if release.is_empty() {
            String::new()
        } else {
            format!(" (Android {release}, {model})")
        }
    ));
    steps.push(format!("screendump: {screendump_info}"));
    if !adb_devices.is_empty() {
        steps.push(format!("adb devices:\n{adb_devices}"));
    }
    steps.push(format!("serial log: {} ({} lines)", serial_log.display(), log.lines().count()));
    let highlights = boot_highlights(&log);
    if !highlights.is_empty() {
        steps.push(format!("serial highlights (last {}):\n{}", highlights.len(), highlights.join("\n")));
    }
    let tail = log_tail(&log, 10);
    if !tail.is_empty() {
        steps.push(format!("serial tail:\n{tail}"));
    }
    match exited {
        Some(status) => steps.push(format!("QEMU exited ({status})")),
        None => steps.push("QEMU did not exit".to_string()),
    }

    if boot_completed {
        steps.push(
            "boot-android OK: Android booted (sys.boot_completed=1 over adb); Tier S reached"
                .to_string(),
        );
        Ok(steps.join("\n"))
    } else {
        Err(format!(
            "{}\nboot-android NOT COMPLETE: sys.boot_completed never became 1 within {}s (last='{}'). \
             See screendump/serial log above to classify (graphics? Ethernet/adbd? init failure?)",
            steps.join("\n"),
            timeout.as_secs(),
            last_prop
        )
        .into())
    }
}

fn size_of(p: &Path) -> u64 {
    std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
}

/// Render a command line (binary + args) for display, quoting args with spaces.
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
            ..QemuConfig::default()
        };
        let joined = cfg.build_args().join(" ");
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
            joined.contains("hostfwd=tcp::5555-:5555"),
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
}
