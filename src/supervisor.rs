//! Phase 1: QEMU supervisor skeleton.
//!
//! Locates the QEMU binary and builds its command line. Actually spawning
//! QEMU and speaking QMP to it comes once QEMU is installed; until then the
//! `plan` subcommand prints the exact command that would be run.

use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone)]
pub struct QemuConfig {
    pub accel: String,
    pub memory_mb: u32,
    pub smp: u32,
    pub qmp_port: u16,
    pub headless: bool,
}

impl Default for QemuConfig {
    fn default() -> Self {
        Self {
            accel: "whpx".to_string(),
            memory_mb: 6144,
            smp: 4,
            qmp_port: 4444,
            headless: true,
        }
    }
}

impl QemuConfig {
    /// Command-line arguments (excluding the binary itself).
    pub fn build_args(&self) -> Vec<String> {
        vec![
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
        ]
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
        };
        let joined = cfg.build_args().join(" ");
        assert!(joined.contains("-accel kvm"), "args: {joined}");
        assert!(joined.contains("-m 8192"), "args: {joined}");
        assert!(joined.contains("-display sdl"), "args: {joined}");
        assert!(joined.contains(":5555"), "args: {joined}");
    }
}
