//! QEMU supervisor: locate QEMU, build its command line, spawn it, and
//! drive it over QMP. The `smoke` subcommand proves QEMU itself starts;
//! `boot-linux` (Phase 2a) proves guest code actually executes by booting
//! a tiny kernel+initramfs and checking its serial log for a sentinel.

use std::io::{BufRead, BufReader, Write};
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
    pub serial_log: Option<PathBuf>,
    /// -no-reboot: a guest reboot (e.g. panic=-1) exits QEMU instead of
    /// rebooting. Poweroff exits regardless.
    pub no_reboot: bool,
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
            no_reboot: false,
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
        if let Some(log) = &self.serial_log {
            args.push("-serial".to_string());
            args.push(format!("file:{}", log.display()));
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

/// Locate qemu-system-x86_64: $FGO_EMU_QEMU, then PATH, then common install dirs.
pub fn locate_qemu() -> Option<QemuInfo> {
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Ok(p) = std::env::var("FGO_EMU_QEMU") {
        candidates.push(PathBuf::from(p));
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
pub const GUEST_MARKER: &str = "FGO-EMU-GUEST-MARKER-OK";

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
    }
}
