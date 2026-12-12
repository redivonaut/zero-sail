//! Phase 5 first-run UX (see docs/packaging.md §3 and the README
//! Packaging section): the `setup` console wizard and the `checkpoint`
//! disk-file checkpoint commands.
//!
//! `setup` walks a new user through the first-run steps — prerequisite
//! checks (QEMU via `supervisor::locate_qemu`, adb via
//! `supervisor::locate_adb`, the Windows `HypervisorPlatform` feature),
//! the chosen guest profile's images (with an offer to run the
//! profile's `scripts/prepare-*.py` prep script), and the user-supplied
//! FGO splits — then prints the exact `fgo-test` command line to run
//! next. Every step works non-interactively via flags (`--guest`,
//! `--apk-dir`, `--memory`, `--yes`) for CI: with any of those flags,
//! or when stdin is not a terminal, no prompt is ever shown.
//!
//! `checkpoint` wraps the repo's disk-file checkpoint convention
//! (`images/checkpoints/<name>.qcow2` plus a `.sha256` and a `.txt`
//! record beside it — the layout the 2026-12-11 post-download
//! checkpoints established, see docs/snapshots.md): `save` copies the
//! profile's data disk while QEMU is off, verifies the copy with
//! `qemu-img check` + sha256, and records both; `list` tabulates the
//! checkpoints with a sha256 re-verification; `restore` copies a
//! checkpoint back over the profile data disk (keeping a `.bak` of
//! the current disk first) and re-checks; `delete` removes a
//! checkpoint's qcow2 and both records (checkpoint names are unique
//! and `save` refuses to overwrite, so `delete` is how a stale one is
//! cleared). These are disk-file
//! checkpoints, not internal qcow2 snapshots: `savevm` is
//! migration-blocked on the WHPX path (docs/troubleshooting.md), and
//! a restore is a cold boot — RAM state is never carried.

use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::guest_profile;
use crate::supervisor;

// ---------------------------------------------------------------------
// Paths / names
// ---------------------------------------------------------------------

/// Checkpoint convention directory, cwd-relative like every other
/// `images/...` path in the repo (docs/packaging.md §2).
fn checkpoint_dir() -> PathBuf {
    PathBuf::from("images/checkpoints")
}

/// The qcow2 file for a checkpoint name: `<dir>/<name>.qcow2`.
fn checkpoint_qcow2_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.qcow2"))
}

/// The `.sha256` record beside a checkpoint qcow2.
fn sha_record_path(qcow2: &Path) -> PathBuf {
    qcow2.with_extension("qcow2.sha256")
}

/// The `.txt` metadata record beside a checkpoint qcow2.
fn txt_record_path(qcow2: &Path) -> PathBuf {
    qcow2.with_extension("qcow2.txt")
}

/// Checkpoint names are filename-safe tokens (no separators, no `..`,
/// no leading/trailing dot); they only ever name files under the
/// checkpoint directory.
fn valid_checkpoint_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('.')
        && !name.ends_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// The guest profiles `--profile` accepts; must stay in sync with
/// `guest_profile` in main.rs (an unknown name would silently pick the
/// android-x86 fallback disk there).
const PROFILE_NAMES: [&str; 3] = ["android-x86", "bliss", "bliss16"];

fn valid_profile(name: &str) -> bool {
    PROFILE_NAMES.contains(&name)
}

/// The profile a recorded `source_disk` path belongs to (for `list`
/// records that predate the `profile:` field).
fn profile_from_disk_path(p: &Path) -> Option<&'static str> {
    match p.file_name().and_then(|n| n.to_str()) {
        Some("android-data.qcow2") => Some("android-x86"),
        Some("bliss-data.qcow2") => Some("bliss"),
        Some("bliss16-data.qcow2") => Some("bliss16"),
        _ => None,
    }
}

/// Absolute-ish display path for records (cwd-joined when relative;
/// no canonicalize, so records stay plain `E:\...`-style paths;
/// Windows records use backslashes throughout, matching the
/// checkpoint-disk.ps1 convention).
fn abs_display(p: &Path) -> String {
    let s = if p.is_absolute() {
        p.display().to_string()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(p).display().to_string())
            .unwrap_or_else(|_| p.display().to_string())
    };
    #[cfg(windows)]
    let s = s.replace('/', "\\");
    s
}

// ---------------------------------------------------------------------
// Small CLI helpers
// ---------------------------------------------------------------------

/// First `--flag value` pair in `args[1..]` (args[0] is the
/// subcommand), value as `&str`.
fn flag_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let mut i = 1;
    while i + 1 < args.len() {
        if args[i] == flag {
            return Some(args[i + 1].as_str());
        }
        i += 1;
    }
    None
}

/// Whether a bare `--flag` appears in `args[1..]`.
fn has_flag(args: &[String], flag: &str) -> bool {
    args.iter().skip(1).any(|a| a == flag)
}

/// Read one trimmed stdin line for an interactive prompt; an empty
/// answer yields `default`. `None` on EOF/read error.
fn prompt_line(question: &str, default: Option<&str>) -> Option<String> {
    print!("{question}");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    match std::io::stdin().read_line(&mut line) {
        Ok(0) | Err(_) => None,
        Ok(_) => {
            let t = line.trim();
            Some(if t.is_empty() {
                default.unwrap_or("").to_string()
            } else {
                t.to_string()
            })
        }
    }
}

/// Interactive y/N confirmation; anything unparseable (or EOF) takes
/// `default_yes`.
fn confirm(question: &str, default_yes: bool) -> bool {
    match prompt_line(question, None) {
        None => default_yes,
        Some(a) => match a.to_ascii_lowercase().as_str() {
            "y" | "yes" => true,
            "n" | "no" => false,
            _ => default_yes,
        },
    }
}

/// Human-readable byte size (GiB/MiB/B).
fn human_size(bytes: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;
    if bytes >= GIB {
        format!("{:.2} GiB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    } else {
        format!("{bytes} B")
    }
}

/// Days-since-Unix-epoch -> civil (year, month, day); Howard Hinnant's
/// `civil_from_days` algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Unix `secs` -> "YYYY-MM-DD HH:MM:SS UTC" (std has no local-time
/// API and the repo keeps dependencies minimal; records say UTC).
fn format_utc_epoch(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
        m,
        d,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn utc_now() -> String {
    format_utc_epoch(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
    )
}

// ---------------------------------------------------------------------
// SHA-256 (FIPS 180-4)
// ---------------------------------------------------------------------

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Streaming SHA-256. Hand-rolled because the repo keeps dependencies
/// minimal (serde/serde_json/sysinfo) and checkpoint records need a
/// sha256 beside each qcow2. Unit-tested against the standard vectors.
struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buflen: usize,
    len: u64,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0; 64],
            buflen: 0,
            len: 0,
        }
    }

    /// Feed bytes, tracking the total length (block buffering only).
    fn update(&mut self, mut data: &[u8]) {
        self.len += data.len() as u64;
        if self.buflen > 0 {
            let take = std::cmp::min(64 - self.buflen, data.len());
            self.buf[self.buflen..self.buflen + take].copy_from_slice(&data[..take]);
            self.buflen += take;
            data = &data[take..];
            if self.buflen == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buflen = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buflen = data.len();
        }
    }

    /// Pad + finalize; returns the 32-byte digest (big-endian).
    fn finalize(mut self) -> [u8; 32] {
        let rem = (self.len % 64) as usize;
        let zeros = if rem < 56 { 55 - rem } else { 119 - rem };
        let mut tail = vec![0u8; zeros + 9];
        tail[0] = 0x80;
        tail[zeros + 1..].copy_from_slice(&self.len.wrapping_mul(8).to_be_bytes());
        // Feed the padding without touching the length counter.
        let mut feed = &tail[..];
        if self.buflen > 0 {
            let take = std::cmp::min(64 - self.buflen, feed.len());
            self.buf[self.buflen..self.buflen + take].copy_from_slice(&feed[..take]);
            self.buflen += take;
            feed = &feed[take..];
            if self.buflen == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buflen = 0;
            }
        }
        while feed.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&feed[..64]);
            self.compress(&block);
            feed = &feed[64..];
        }
        debug_assert!(feed.is_empty());
        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[4 * i],
                block[4 * i + 1],
                block[4 * i + 2],
                block[4 * i + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        let st = &mut self.state;
        st[0] = st[0].wrapping_add(a);
        st[1] = st[1].wrapping_add(b);
        st[2] = st[2].wrapping_add(c);
        st[3] = st[3].wrapping_add(d);
        st[4] = st[4].wrapping_add(e);
        st[5] = st[5].wrapping_add(f);
        st[6] = st[6].wrapping_add(g);
        st[7] = st[7].wrapping_add(h);
    }
}

/// Uppercase hex of a 32-byte digest.
fn hex_upper(digest: &[u8; 32]) -> String {
    digest.iter().map(|b| format!("{b:02X}")).collect()
}

/// Uppercase hex sha256 of an in-memory buffer (test vectors).
#[cfg(test)]
fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex_upper(&h.finalize())
}

/// Uppercase hex sha256 of a file, streamed (checkpoint disks are
/// multi-GB).
fn sha256_file_upper(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex_upper(&h.finalize()))
}

// ---------------------------------------------------------------------
// setup — first-run wizard
// ---------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Ok,
    Warn,
    Fail,
}

fn status_tag(st: Status) -> &'static str {
    match st {
        Status::Ok => "OK  ",
        Status::Warn => "WARN",
        Status::Fail => "FAIL",
    }
}

fn report(label: &str, st: Status, msg: &str) {
    println!("  {label:<18} {}  {msg}", status_tag(st));
}

/// QEMU prerequisite: the same lookup every spawning subcommand uses.
fn check_qemu() -> (Status, String) {
    match supervisor::locate_qemu() {
        Some(info) => (
            Status::Ok,
            format!("{} — {}", info.path.display(), info.version_line),
        ),
        None => (
            Status::Fail,
            "qemu-system-x86_64 not found — install it:\n\
             \x20        winget install -e --id SoftwareFreedomConservancy.QEMU\n\
             \x20        (commonly published WinGet id; docs/user-guide.md §1), or\n\
             \x20        https://www.qemu.org/download/#windows — add C:\\Program Files\\qemu\n\
             \x20        to PATH, or set ZERO_SAIL_QEMU"
                .to_string(),
        ),
    }
}

/// adb prerequisite: the same lookup `fgo-test`/`boot-android` use.
fn check_adb() -> (Status, String) {
    match supervisor::locate_adb() {
        Some(p) => (Status::Ok, p.display().to_string()),
        None => (
            Status::Fail,
            "adb not found — install it:\n\
             \x20        winget install --id Google.PlatformTools -e\n\
             \x20        (locate_adb also searches %LOCALAPPDATA%\\Microsoft\\WinGet\\\n\
             \x20        Packages\\Google.PlatformTools*\\platform-tools\\; docs/user-guide.md §1)"
                .to_string(),
        ),
    }
}

/// Windows `HypervisorPlatform` feature state, probed read-only.
///
/// A running hypervisor (CPUID leaf 1 ECX bit 31) proves WHPX works
/// right now, regardless of which feature launched it at boot
/// (Hyper-V, VBS, HypervisorPlatform). With no hypervisor running the
/// authoritative check (`Get-WindowsOptionalFeature -Online`) needs
/// elevation (probed: it fails unelevated on this host), so the state
/// is reported as unknown together with the elevated check/enable
/// commands and the user-guide pointer. TCG never needs the feature.
fn check_hypervisor() -> (Status, String) {
    if !cfg!(windows) {
        return (
            Status::Ok,
            "not Windows — HypervisorPlatform not applicable".to_string(),
        );
    }
    #[cfg(target_arch = "x86_64")]
    {
        let r = core::arch::x86_64::__cpuid_count(1, 0);
        if r.ecx & (1 << 31) != 0 {
            return (
                Status::Ok,
                "a hypervisor is running (CPUID virt bit) — WHPX usable".to_string(),
            );
        }
    }
    let accel = crate::probe::recommended_accel_only();
    let tcg_note = if accel == "tcg" {
        " (recommended accel is tcg — the feature is not needed for TCG)"
    } else {
        ""
    };
    (
        Status::Warn,
        format!(
            "could not confirm HypervisorPlatform read-only{tcg_note}; the\n\
             \x20        authoritative check needs an elevated PowerShell:\n\
             \x20        Get-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform\n\
             \x20        enable (may need a reboot before WHPX works):\n\
             \x20        Enable-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform -All\n\
             \x20        docs/user-guide.md (HypervisorPlatform section)"
        ),
    )
}

/// Whether `python` can be spawned (the prep scripts need it).
fn python_available() -> bool {
    let mut cmd = Command::new("python");
    cmd.arg("--version");
    supervisor::run_with_timeout(&mut cmd, Duration::from_secs(20))
        .map(|(st, _)| st.success())
        .unwrap_or(false)
}

/// Run a prep-script command line with inherited stdio (streamed).
fn run_streaming(command_line: &str) -> Result<(), String> {
    let mut parts = command_line.split_whitespace();
    let program = parts.next().ok_or_else(|| "empty command".to_string())?;
    let status = Command::new(program)
        .args(parts)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|e| format!("failed to start {program}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{command_line} exited with {status}"))
    }
}

/// The splits check: base APK + the ABI-matching config split are
/// required; `main.N` expansion files are optional (FGO downloads its
/// asset pack in-game — the v2.141.1 xapk ships none).
fn check_fgo_splits(apk_dir: &Path) -> (Status, String) {
    let xapk_hint = "extract your own .xapk into it (a .xapk is a ZIP: \
                     `Expand-Archive <file>.xapk <dir>` in PowerShell, or 7-Zip); \
                     Zero Sail never downloads splits (docs/user-guide.md §4)";
    let entries = match std::fs::read_dir(apk_dir) {
        Ok(e) => e,
        Err(_) => {
            return (
                Status::Fail,
                format!("no splits directory at {} — {xapk_hint}", apk_dir.display()),
            )
        }
    };
    let mut apks: Vec<String> = Vec::new();
    for e in entries.flatten() {
        let p = e.path();
        if p.extension().map(|x| x == "apk").unwrap_or(false) {
            if let Some(n) = p.file_name().and_then(|n| n.to_str()) {
                apks.push(n.to_string());
            }
        }
    }
    apks.sort();
    if apks.is_empty() {
        return (
            Status::Fail,
            format!("{} contains no .apk files — {xapk_hint}", apk_dir.display()),
        );
    }
    let dir_abi = apk_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_string();
    let has_base = apks.iter().any(|n| n == "com.aniplex.fategrandorder.apk");
    let config_names = [
        format!("config.{dir_abi}.apk"),
        format!("split_config.{dir_abi}.apk"),
    ];
    let has_config = config_names.iter().any(|c| apks.contains(c));
    let mains: Vec<&String> = apks
        .iter()
        .filter(|n| n.starts_with("main.") && n.ends_with(".apk"))
        .collect();
    if !has_base || !has_config {
        let mut missing: Vec<String> = Vec::new();
        if !has_base {
            missing.push("com.aniplex.fategrandorder.apk (base)".to_string());
        }
        if !has_config {
            missing.push(config_names.join(" or "));
        }
        return (
            Status::Fail,
            format!(
                "{} is missing: {} (found: {}) — {xapk_hint}",
                apk_dir.display(),
                missing.join(", "),
                apks.join(", ")
            ),
        );
    }
    let main_note = if mains.is_empty() {
        " (no main.N expansion files — expected: FGO downloads its ~1.37 GB asset pack in-game)"
    } else {
        " (expansion files present)"
    };
    (
        Status::Ok,
        format!(
            "{} — base + config.{dir_abi} split present: {}{main_note}",
            apk_dir.display(),
            apks.join(", ")
        ),
    )
}

/// The exact `fgo-test` command line the wizard ends with.
/// `--no-reinstall` is only suggested when the profile data disk
/// already exists (the operator's persistent-disk case: splits are
/// asserted present, pm path + version still verified); a fresh
/// guest must install on the first run. `bliss16` gets the
/// known-working `--accel tcg --cpu max` form (WHPX arm64 is blocked
/// upstream — README Phase 4).
fn next_fgo_command(guest: &str, apk_dir: &Path, memory_mb: u32, no_reinstall: bool) -> String {
    let mut s = format!(
        "zero-sail fgo-test --guest {guest} --apk-dir {} --window --memory {memory_mb}",
        apk_dir.display()
    );
    if no_reinstall {
        s.push_str(" --no-reinstall");
    }
    if guest == "bliss16" {
        s.push_str(" --accel tcg --cpu max");
    }
    s
}

/// Usage text for `zero-sail setup --help`.
const SETUP_USAGE: &str = "\
zero-sail setup — first-run wizard (Phase 5)

USAGE:
  zero-sail setup [--guest NAME] [--apk-dir DIR] [--memory MB] [--yes]

Checks the prerequisites (QEMU, adb, the Windows HypervisorPlatform
feature), the chosen guest profile's kernel/initrd/ISO (offering to run
its prepare-*.py prep script), and the user-supplied FGO splits dir,
then prints the exact fgo-test command line to run next.

Guests:      android-x86 (default) | bliss | bliss16
apk-dir:     images/fgo/arm64_v8a (default)
memory:      8192 MB (default)

Non-interactive for CI: --guest/--apk-dir/--yes (or a non-terminal
stdin) suppress all prompts; --yes also accepts running the prep
script when guest files are missing.
";

/// The `setup` subcommand: returns the process exit code.
pub fn run_setup(args: &[String]) -> ExitCode {
    if has_flag(args, "--help") || has_flag(args, "-h") {
        print!("{SETUP_USAGE}");
        return ExitCode::SUCCESS;
    }
    println!("zero-sail setup — first-run wizard");

    // Fail fast on bad flag usage before any slow prerequisite probing.
    for flag in ["--guest", "--apk-dir", "--memory"] {
        if has_flag(args, flag) && flag_value(args, flag).is_none() {
            eprintln!("setup: {flag} requires a value");
            return ExitCode::FAILURE;
        }
    }
    let guest_flag = flag_value(args, "--guest");
    if let Some(g) = guest_flag {
        if !valid_profile(g) {
            eprintln!(
                "setup: unknown --guest {g:?} (valid: android-x86, bliss, bliss16)"
            );
            return ExitCode::FAILURE;
        }
    }
    let apk_flag = flag_value(args, "--apk-dir");
    let yes = has_flag(args, "--yes");
    let memory_mb = match flag_value(args, "--memory") {
        Some(v) => match v.parse::<u32>() {
            Ok(0) | Err(_) => {
                eprintln!("setup: --memory must be a positive integer (MB), got {v:?}");
                return ExitCode::FAILURE;
            }
            Ok(m) => m,
        },
        None => 8192,
    };
    // Non-interactive when stdin is not a terminal OR any decision flag
    // was passed (CI contract: flags alone decide everything).
    let interactive = std::io::stdin().is_terminal() && !yes && guest_flag.is_none() && apk_flag.is_none();

    let mut failures: Vec<String> = Vec::new();

    // [1/4] prerequisites
    println!("\n[1/4] prerequisites");
    let (qst, qmsg) = check_qemu();
    report("QEMU", qst, &qmsg);
    if qst == Status::Fail {
        failures.push("QEMU not found".to_string());
    }
    let (ast, amsg) = check_adb();
    report("adb", ast, &amsg);
    if ast == Status::Fail {
        failures.push("adb not found".to_string());
    }
    let (hst, hmsg) = check_hypervisor();
    report("HypervisorPlatform", hst, &hmsg);

    // [2/4] guest profile (the --guest flag was validated up front)
    let guest_name = if let Some(g) = guest_flag {
        g.to_string()
    } else if interactive {
        let ans = prompt_line(
            "  guest profile — android-x86 | bliss | bliss16 [android-x86]: ",
            Some("android-x86"),
        )
        .unwrap_or_else(|| "android-x86".to_string());
        match ans.as_str() {
            "1" => "android-x86".to_string(),
            "2" => "bliss".to_string(),
            "3" => "bliss16".to_string(),
            n if valid_profile(n) => n.to_string(),
            other => {
                println!("  (unrecognized {other:?} — falling back to android-x86)");
                "android-x86".to_string()
            }
        }
    } else {
        "android-x86".to_string()
    };
    let prof = guest_profile(&[
        String::from("setup"),
        String::from("--guest"),
        guest_name.clone(),
    ]);
    println!("\n[2/4] guest profile: {}", prof.name);
    // (label, path, prep command that would produce it)
    let mut todo: Vec<(String, PathBuf, String)> = Vec::new();
    for (label, path) in [
        ("kernel", &prof.kernel),
        ("initrd", &prof.initrd),
        ("cdrom (ISO)", &prof.cdrom),
    ] {
        if path.exists() {
            println!("  {label:<18} OK    {}", path.display());
        } else {
            println!("  {label:<18} MISSING {}", path.display());
            todo.push((
                label.to_string(),
                path.clone(),
                prof.prepare_command.to_string(),
            ));
        }
    }
    if prof.disk.exists() {
        println!(
            "  {:<18} OK    {}",
            "data disk",
            prof.disk.display()
        );
    } else {
        println!(
            "  {:<18} absent {} — QEMU creates it at first boot; the Alpine\n\
             \x20     formatter guest then lays out the ext4 DATA= partition",
            "data disk",
            prof.disk.display()
        );
        for (label, path) in [
            ("formatter kernel", PathBuf::from("images/vmlinuz-virt")),
            (
                "formatter initrd",
                PathBuf::from("images/initramfs-busybox.cpio.gz"),
            ),
        ] {
            if !path.exists() {
                println!("  {label:<18} MISSING {}", path.display());
                todo.push((
                    label.to_string(),
                    path,
                    "python scripts/prepare-linux-smoke.py".to_string(),
                ));
            }
        }
    }
    if todo.is_empty() {
        println!("  all guest profile files present");
    } else {
        // Deduplicated prep commands, in first-seen order.
        let mut cmds: Vec<&str> = Vec::new();
        for (_, _, cmd) in &todo {
            if !cmds.contains(&cmd.as_str()) {
                cmds.push(cmd);
            }
        }
        for cmd in &cmds {
            println!("  prepare with: {cmd}");
        }
        let run_prep = if yes {
            true
        } else if interactive {
            confirm("  run the prep script(s) now? [y/N]: ", false)
        } else {
            false
        };
        if run_prep {
            if !python_available() {
                println!("  python not found — install Python 3 (or run the prep scripts manually)");
                failures.push("python needed for guest prep not found".to_string());
            } else {
                for cmd in &cmds {
                    let cmd = cmd.to_string();
                    println!("  running: {cmd}");
                    if let Err(e) = run_streaming(&cmd) {
                        failures.push(format!("prep script failed: {e}"));
                    }
                }
                let mut still_missing = 0;
                for (label, path, _) in &todo {
                    if path.exists() {
                        println!("  {label:<18} OK    {} (after prep)", path.display());
                    } else {
                        println!("  {label:<18} STILL MISSING {}", path.display());
                        still_missing += 1;
                    }
                }
                if still_missing > 0 {
                    failures.push(format!(
                        "{} guest profile file(s) still missing after prep",
                        still_missing
                    ));
                }
            }
        } else {
            println!("  (skipped — run the prep command(s) above, then rerun `zero-sail setup`)");
            failures.push(format!("guest profile {} files missing", prof.name));
        }
    }

    // [3/4] FGO splits
    let apk_dir_str = if let Some(d) = apk_flag {
        d.to_string()
    } else if interactive {
        prompt_line(
            "  splits directory [images/fgo/arm64_v8a]: ",
            Some("images/fgo/arm64_v8a"),
        )
        .unwrap_or_else(|| "images/fgo/arm64_v8a".to_string())
    } else {
        "images/fgo/arm64_v8a".to_string()
    };
    let apk_dir = PathBuf::from(apk_dir_str);
    println!("\n[3/4] FGO splits: {}", apk_dir.display());
    let (sst, smsg) = check_fgo_splits(&apk_dir);
    report("splits", sst, &smsg);
    if sst == Status::Fail {
        failures.push(format!("FGO splits missing in {}", apk_dir.display()));
    }

    // [4/4] next step
    println!("\n[4/4] next step");
    let no_reinstall = prof.disk.exists();
    println!("  {}", next_fgo_command(&prof.name, &apk_dir, memory_mb, no_reinstall));
    if no_reinstall {
        println!("  (--no-reinstall assumes this persistent disk already has the splits;\n\
                 \x20    pm path + package version are still verified — drop the flag\n\
                 \x20    for a fresh install)");
    }
    println!("  (windowed SDL: the first click inside the window grabs the pointer,\n\
             \x20    Ctrl+Alt+G releases it)");
    println!("  fgo-test installs/launches FGO and classifies the rank from screendumps\n\
             \x20 + logcat (README rank scale: S boot / A launch / C download / B title / D login)");

    println!();
    if failures.is_empty() {
        println!("setup complete — run the command above when ready.");
        ExitCode::SUCCESS
    } else {
        println!("setup incomplete:");
        for f in &failures {
            println!("  - {f}");
        }
        ExitCode::FAILURE
    }
}

// ---------------------------------------------------------------------
// checkpoint — disk-file checkpoints
// ---------------------------------------------------------------------

/// qemu-img binary: sibling of the located QEMU when present, else the
/// bare name resolved via PATH (same convention as the supervisor).
fn locate_qemu_img() -> Option<PathBuf> {
    let info = supervisor::locate_qemu()?;
    let img_name = if cfg!(windows) {
        "qemu-img.exe"
    } else {
        "qemu-img"
    };
    let sibling = info
        .path
        .parent()
        .map(|p| p.join(img_name))
        .filter(|p| p.exists());
    Some(sibling.unwrap_or_else(|| PathBuf::from(img_name)))
}

/// `qemu-img check <file>`; Ok(output) on exit 0.
fn qemu_img_check(img: &Path, file: &Path) -> Result<String, String> {
    let mut cmd = Command::new(img);
    cmd.arg("check").arg(file);
    match supervisor::run_with_timeout(&mut cmd, Duration::from_secs(300)) {
        Some((st, out)) if st.success() => Ok(out),
        Some((st, out)) => Err(format!("qemu-img check exited with {st}:\n{out}")),
        None => Err("qemu-img check could not be run (failed to start / timed out)".to_string()),
    }
}

/// Refuse to touch a disk a running guest could be writing: try to
/// open it for writing (no truncate) — a QEMU holding its drive makes
/// the open fail on Windows with a sharing violation (error 32).
/// Deliberately per-disk, not a global qemu-system process scan: the
/// repo runs parallel guests on different ports, and an unrelated
/// instance must not block this checkpoint. A copy that raced a live
/// writer is still caught by save's verification (source hashed
/// before AND after the copy + `qemu-img check`), so a torn copy
/// cannot pass silently. The repo convention (the 2026-12-11
/// checkpoint-disk.ps1 records) additionally requires the operator to
/// keep the guest off for the duration.
fn disk_free_for_use(disk: &Path) -> Result<(), String> {
    match std::fs::OpenOptions::new().write(true).open(disk) {
        Ok(_) => Ok(()),
        Err(e) => {
            #[cfg(windows)]
            if e.raw_os_error() == Some(32) {
                return Err(format!(
                    "{} is locked for writing (sharing violation) — a guest is probably\n\
                     running on it; shut it down before checkpointing",
                    disk.display()
                ));
            }
            Err(format!(
                "cannot open {} for writing ({e}); refusing to touch a disk that may be in use",
                disk.display()
            ))
        }
    }
}

/// What a successful `save_checkpoint` produced (paths + verification).
#[derive(Debug)]
struct SaveInfo {
    checkpoint: PathBuf,
    sha_record: PathBuf,
    txt_record: PathBuf,
    source_disk: PathBuf,
    profile: String,
    size_bytes: u64,
    sha256: String,
    check: String,
    created: String,
}

/// Copy `disk` to `<dir>/<name>.qcow2` (refusing to overwrite), verify
/// the copy (sha256 against the source + `qemu-img check`), and write
/// the `.sha256` + `.txt` records beside it. Pure path logic — the
/// CLI layer resolves the profile disk; unit tests drive this with
/// scratch dirs.
fn save_checkpoint(disk: &Path, profile: &str, name: &str, dir: &Path) -> Result<SaveInfo, String> {
    if !valid_profile(profile) {
        return Err(format!(
            "unknown profile {profile:?} (valid: android-x86, bliss, bliss16)"
        ));
    }
    if !valid_checkpoint_name(name) {
        return Err(format!(
            "invalid checkpoint name {name:?} (allowed: letters, digits, '.', '_', '-';\n\
             no leading/trailing dot; max 100 chars)"
        ));
    }
    if !disk.exists() {
        return Err(format!(
            "data disk {} does not exist — boot the guest once first, or check --profile",
            disk.display()
        ));
    }
    disk_free_for_use(disk)?;
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let dest = checkpoint_qcow2_path(dir, name);
    if dest.exists() || sha_record_path(&dest).exists() || txt_record_path(&dest).exists() {
        return Err(format!(
            "checkpoint {name:?} already exists in {} — delete it first (names are unique)",
            dir.display()
        ));
    }
    // Hash the source before AND after the copy: if a writer touched
    // it mid-copy, the two source hashes (and the copy's) disagree and
    // the checkpoint is dropped — a torn copy can't pass silently.
    let sha_src_before =
        sha256_file_upper(disk).map_err(|e| format!("cannot hash {}: {e}", disk.display()))?;
    std::fs::copy(disk, &dest)
        .map_err(|e| format!("copy {} -> {} failed: {e}", disk.display(), dest.display()))?;
    let size = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
    let sha_cp =
        sha256_file_upper(&dest).map_err(|e| format!("cannot hash {}: {e}", dest.display()))?;
    let sha_src_after =
        sha256_file_upper(disk).map_err(|e| format!("cannot hash {}: {e}", disk.display()))?;
    if sha_src_before != sha_cp || sha_src_after != sha_cp {
        let _ = std::fs::remove_file(&dest);
        return Err(format!(
            "copy verification failed: sha256 mismatch (source-before {sha_src_before},\n\
             source-after {sha_src_after}, copy {sha_cp}) — the disk changed during the copy;\n\
             keep the guest off and retry. Checkpoint file removed."
        ));
    }
    let sha_src = sha_src_before;
    let check = match locate_qemu_img() {
        Some(img) => match qemu_img_check(&img, &dest) {
            Ok(_) => "exit=0".to_string(),
            Err(e) => {
                let _ = std::fs::remove_file(&dest);
                return Err(format!(
                    "qemu-img check failed on the copy — checkpoint file removed: {e}"
                ));
            }
        },
        None => "skipped (qemu-img not found)".to_string(),
    };
    let created = utc_now();
    let sha_path = sha_record_path(&dest);
    std::fs::write(&sha_path, format!("{sha_cp}  {}\n", dest.display()))
        .map_err(|e| format!("cannot write {}: {e}", sha_path.display()))?;
    let txt_path = txt_record_path(&dest);
    let record = format!(
        "checkpoint-tool: zero-sail checkpoint\n\
         action: Save\n\
         checkpoint_name: {name}\n\
         profile: {profile}\n\
         checkpoint: {}\n\
         source_disk: {}\n\
         source_size_bytes: {size}\n\
         source_sha256: {sha_src}\n\
         checkpoint_size_bytes: {size}\n\
         checkpoint_sha256: {sha_cp}\n\
         created: {created}\n\
         qemu_img_check: {check}\n\
         notes: Restore reverts the disk only; RAM state is not restored (cold boot). \
         Checkpoint helps only while the server asset version is unchanged.\n",
        abs_display(&dest),
        abs_display(disk),
    );
    std::fs::write(&txt_path, record)
        .map_err(|e| format!("cannot write {}: {e}", txt_path.display()))?;
    Ok(SaveInfo {
        checkpoint: dest,
        sha_record: sha_path,
        txt_record: txt_path,
        source_disk: disk.to_path_buf(),
        profile: profile.to_string(),
        size_bytes: size,
        sha256: sha_cp,
        check,
        created,
    })
}

/// One row of `checkpoint list`.
#[derive(Debug)]
struct CheckpointInfo {
    name: String,
    profile: Option<String>,
    size_bytes: u64,
    created: Option<String>,
    recorded_sha: Option<String>,
    /// `Some(true/false)` when verification ran and a record existed;
    /// `None` when skipped (`--no-verify`) or nothing to compare.
    verified: Option<bool>,
}

/// Read one `key: value` line from a `.txt` record.
fn record_field(txt: &str, key: &str) -> Option<String> {
    txt.lines()
        .find_map(|l| l.strip_prefix(&format!("{key}:")))
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Tabulate `<dir>/*.qcow2` (name, profile, size, created, recorded
/// sha256, and — unless `verify` is false — a sha256 re-verification).
fn list_checkpoints(dir: &Path, verify: bool) -> Result<Vec<CheckpointInfo>, String> {
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("cannot read {}: {e}", dir.display())),
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("qcow2") {
            continue;
        }
        let name = match path.file_stem().and_then(|s| s.to_str()) {
            Some(n) => n.to_string(),
            None => continue,
        };
        let size_bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let txt = std::fs::read_to_string(txt_record_path(&path)).unwrap_or_default();
        let profile = record_field(&txt, "profile").or_else(|| {
            record_field(&txt, "source_disk")
                .and_then(|d| profile_from_disk_path(Path::new(&d)).map(str::to_string))
        });
        let created = record_field(&txt, "created");
        let recorded_sha = std::fs::read_to_string(sha_record_path(&path))
            .ok()
            .and_then(|s| s.split_whitespace().next().map(str::to_string));
        let verified = if verify {
            match (&recorded_sha, sha256_file_upper(&path).ok()) {
                (Some(want), Some(got)) => Some(want.eq_ignore_ascii_case(&got)),
                _ => None,
            }
        } else {
            None
        };
        out.push(CheckpointInfo {
            name,
            profile,
            size_bytes,
            created,
            recorded_sha,
            verified,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// What a successful `restore_checkpoint` did.
#[derive(Debug)]
struct RestoreInfo {
    checkpoint: PathBuf,
    disk: PathBuf,
    backup: Option<PathBuf>,
    check: String,
    verified_sha: Option<String>,
}

/// Copy `cp` over `disk` (keeping `<disk>.bak` of the previous disk
/// when one exists), after verifying `cp` against its `.sha256`
/// record. The caller handles the confirm prompt and profile→path
/// resolution; this core is path-explicit for unit tests.
fn restore_checkpoint(cp: &Path, disk: &Path) -> Result<RestoreInfo, String> {
    if !cp.exists() {
        return Err(format!("checkpoint {} does not exist", cp.display()));
    }
    let recorded = std::fs::read_to_string(sha_record_path(cp))
        .ok()
        .and_then(|s| s.split_whitespace().next().map(str::to_string));
    let got =
        sha256_file_upper(cp).map_err(|e| format!("cannot hash {}: {e}", cp.display()))?;
    let verified_sha = match recorded {
        Some(want) => {
            if !want.eq_ignore_ascii_case(&got) {
                return Err(format!(
                    "sha256 mismatch for {}: recorded {want}, actual {got} — refusing to restore",
                    cp.display()
                ));
            }
            Some(got)
        }
        None => None,
    };
    if disk.exists() {
        disk_free_for_use(disk)?;
    }
    let backup = if disk.exists() {
        let bak = PathBuf::from(format!("{}.bak", disk.display()));
        std::fs::copy(disk, &bak).map_err(|e| {
            format!(
                "cannot back up {} -> {}: {e}",
                disk.display(),
                bak.display()
            )
        })?;
        Some(bak)
    } else {
        None
    };
    std::fs::copy(cp, disk)
        .map_err(|e| format!("restore copy {} -> {} failed: {e}", cp.display(), disk.display()))?;
    let check = match locate_qemu_img() {
        Some(img) => match qemu_img_check(&img, disk) {
            Ok(_) => "exit=0".to_string(),
            Err(e) => {
                return Err(format!(
                    "disk was replaced but qemu-img check failed — inspect {} \
                     (previous content kept at {}): {e}",
                    disk.display(),
                    backup
                        .as_ref()
                        .map(|b| b.display().to_string())
                        .unwrap_or_else(|| "none (disk was absent)".to_string())
                ))
            }
        },
        None => "skipped (qemu-img not found)".to_string(),
    };
    Ok(RestoreInfo {
        checkpoint: cp.to_path_buf(),
        disk: disk.to_path_buf(),
        backup,
        check,
        verified_sha,
    })
}

/// Remove `<dir>/<name>.qcow2` and its `.sha256`/`.txt` records.
/// Checkpoint names are unique and `save` refuses to overwrite, so
/// `delete` is how a stale checkpoint is cleared. Err when none of
/// the three files exist; returns the removed paths.
fn delete_checkpoint(name: &str, dir: &Path) -> Result<Vec<PathBuf>, String> {
    if !valid_checkpoint_name(name) {
        return Err(format!(
            "invalid checkpoint name {name:?} (allowed: letters, digits, '.', '_', '-';\n\
             no leading/trailing dot; max 100 chars)"
        ));
    }
    let qcow2 = checkpoint_qcow2_path(dir, name);
    let sha = sha_record_path(&qcow2);
    let txt = txt_record_path(&qcow2);
    let present: Vec<PathBuf> = [qcow2, sha, txt]
        .iter()
        .filter(|p| p.exists())
        .cloned()
        .collect();
    if present.is_empty() {
        return Err(format!(
            "no checkpoint {name:?} in {} — nothing to delete",
            dir.display()
        ));
    }
    let mut removed = Vec::new();
    for p in present {
        std::fs::remove_file(&p).map_err(|e| format!("cannot remove {}: {e}", p.display()))?;
        removed.push(p);
    }
    Ok(removed)
}

fn require_profile(args: &[String], action: &str) -> Result<String, String> {
    match flag_value(args, "--profile") {
        None => Err(format!(
            "{action}: --profile is required (android-x86 | bliss | bliss16)"
        )),
        Some(p) if valid_profile(p) => Ok(p.to_string()),
        Some(p) => Err(format!(
            "{action}: unknown profile {p:?} (valid: android-x86, bliss, bliss16)"
        )),
    }
}

fn require_name(args: &[String], action: &str) -> Result<String, String> {
    match flag_value(args, "--name") {
        None => Err(format!("{action}: --name is required")),
        Some(n) if valid_checkpoint_name(n) => Ok(n.to_string()),
        Some(n) => Err(format!(
            "{action}: invalid checkpoint name {n:?} (allowed: letters, digits, '.', '_', '-';\n\
             no leading/trailing dot; max 100 chars)"
        )),
    }
}

fn cmd_checkpoint_save(args: &[String]) -> ExitCode {
    let profile = match require_profile(args, "save") {
        Ok(p) => p,
        Err(e) => {
            eprintln!("checkpoint {e}");
            return ExitCode::FAILURE;
        }
    };
    let name = match require_name(args, "save") {
        Ok(n) => n,
        Err(e) => {
            eprintln!("checkpoint {e}");
            return ExitCode::FAILURE;
        }
    };
    let prof = guest_profile(&[
        String::from("checkpoint"),
        String::from("--guest"),
        profile.clone(),
    ]);
    match save_checkpoint(&prof.disk, &profile, &name, &checkpoint_dir()) {
        Ok(info) => {
            println!("checkpoint saved: {}", info.checkpoint.display());
            println!("  profile:   {}", info.profile);
            println!("  source:    {} ({})", info.source_disk.display(), human_size(info.size_bytes));
            println!("  sha256:    {}", info.sha256);
            println!("  qemu-img:  {}", info.check);
            println!("  created:   {}", info.created);
            println!("  records:   {}", info.sha_record.display());
            println!("             {}", info.txt_record.display());
            println!("  note: restore reverts the disk only — cold boot, RAM state is not carried.");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("checkpoint save FAILED: {e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_checkpoint_list(args: &[String]) -> ExitCode {
    let no_verify = has_flag(args, "--no-verify");
    let items = match list_checkpoints(&checkpoint_dir(), !no_verify) {
        Ok(items) => items,
        Err(e) => {
            eprintln!("checkpoint list FAILED: {e}");
            return ExitCode::FAILURE;
        }
    };
    if items.is_empty() {
        println!(
            "no checkpoints in {} — save one with:\n  zero-sail checkpoint save --profile P --name N",
            checkpoint_dir().display()
        );
        return ExitCode::SUCCESS;
    }
    // Column widths from the data (name/profile/size/created/sha256).
    let sha_cell = |it: &CheckpointInfo| match it.verified {
        Some(true) => "ok".to_string(),
        Some(false) => "MISMATCH".to_string(),
        None => {
            if it.recorded_sha.is_some() {
                "skipped".to_string()
            } else {
                "no record".to_string()
            }
        }
    };
    let created_cell = |it: &CheckpointInfo| -> String {
        if let Some(c) = &it.created {
            return c.clone();
        }
        std::fs::metadata(checkpoint_dir().join(format!("{}.qcow2", it.name)))
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| format_utc_epoch(d.as_secs()))
            .unwrap_or_else(|| "?".to_string())
    };
    let w_name = std::cmp::max(4, items.iter().map(|i| i.name.len()).max().unwrap_or(4));
    let w_prof = std::cmp::max(7, items.iter().filter_map(|i| i.profile.as_ref()).map(|p| p.len()).max().unwrap_or(7));
    let w_size = std::cmp::max(4, items.iter().map(|i| human_size(i.size_bytes).len()).max().unwrap_or(4));
    let w_date = std::cmp::max(7, items.iter().map(|i| created_cell(i).len()).max().unwrap_or(7));
    println!(
        "{:<w_name$}  {:<w_prof$}  {:>w_size$}  {:<w_date$}  sha256",
        "name",
        "profile",
        "size",
        "created",
        w_name = w_name,
        w_prof = w_prof,
        w_size = w_size,
        w_date = w_date,
    );
    for it in &items {
        println!(
            "{:<w_name$}  {:<w_prof$}  {:>w_size$}  {:<w_date$}  {}",
            it.name,
            it.profile.as_deref().unwrap_or("?"),
            human_size(it.size_bytes),
            created_cell(it),
            sha_cell(it),
            w_name = w_name,
            w_prof = w_prof,
            w_size = w_size,
            w_date = w_date,
        );
    }
    if no_verify {
        println!("(--no-verify: sha256 column shows record presence only)");
    }
    ExitCode::SUCCESS
}

fn cmd_checkpoint_restore(args: &[String]) -> ExitCode {
    let profile = match require_profile(args, "restore") {
        Ok(p) => p,
        Err(e) => {
            eprintln!("checkpoint {e}");
            return ExitCode::FAILURE;
        }
    };
    let name = match require_name(args, "restore") {
        Ok(n) => n,
        Err(e) => {
            eprintln!("checkpoint {e}");
            return ExitCode::FAILURE;
        }
    };
    let prof = guest_profile(&[
        String::from("checkpoint"),
        String::from("--guest"),
        profile.clone(),
    ]);
    let cp = checkpoint_qcow2_path(&checkpoint_dir(), &name);
    // Warn before the confirm that a previous restore's .bak is about
    // to be overwritten (restore_checkpoint copies over it silently).
    let bak_path = PathBuf::from(format!("{}.bak", prof.disk.display()));
    if prof.disk.exists() && bak_path.exists() {
        println!(
            "note: {} already exists and will be overwritten by this restore",
            bak_path.display()
        );
    }
    if !has_flag(args, "--yes") {
        if !std::io::stdin().is_terminal() {
            eprintln!(
                "checkpoint restore: refusing to overwrite {} without confirmation\n\
                 in non-interactive mode — rerun with --yes if you really mean it",
                prof.disk.display()
            );
            return ExitCode::FAILURE;
        }
        if !confirm(
            &format!(
                "restore {} over {} (current disk -> {}.bak)? [y/N]: ",
                cp.display(),
                prof.disk.display(),
                prof.disk.display()
            ),
            false,
        ) {
            println!("restore aborted (no changes)");
            return ExitCode::SUCCESS;
        }
    }
    match restore_checkpoint(&cp, &prof.disk) {
        Ok(info) => {
            println!("checkpoint restored: {}", info.checkpoint.display());
            println!("  -> disk:    {}", info.disk.display());
            match &info.backup {
                Some(b) => println!("  backup:    {} (previous disk)", b.display()),
                None => println!("  backup:    none (data disk was absent — created from the checkpoint)"),
            }
            println!(
                "  sha256:    {}",
                info.verified_sha.unwrap_or_else(|| "no record (unverified)".to_string())
            );
            println!("  qemu-img:  {}", info.check);
            println!("  note: cold boot — RAM state is not restored. The guest reverts to the");
            println!("        checkpoint point; if the persistent disk already has the FGO splits,");
            println!("        `fgo-test --no-reinstall` resumes without reinstalling.");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("checkpoint restore FAILED: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Usage text for `zero-sail checkpoint --help`.
const CHECKPOINT_USAGE: &str = "\
zero-sail checkpoint — disk-file checkpoints under images/checkpoints/
(savevm is WHPX-blocked, so checkpoints are disk files, not internal
snapshots; a restore is a cold boot — RAM state is never carried)

USAGE:
  zero-sail checkpoint save --profile P --name N
                             Copy the profile's data disk (QEMU off for
                             it) to <name>.qcow2, verify with
                             qemu-img check + sha256, and record both
                             beside it. Refuses to overwrite.
  zero-sail checkpoint list [--no-verify]
                             Table of checkpoints (name, profile, size,
                             created, sha256 ok?); --no-verify skips
                             the sha256 re-hash.
  zero-sail checkpoint restore --profile P --name N [--yes]
                             Copy a checkpoint back over the profile's
                             data disk (keeps a .bak of the current
                             disk first; re-verifies sha256 +
                             qemu-img check). Confirmation unless --yes.
  zero-sail checkpoint delete --name N [--yes]
                             Remove a checkpoint (qcow2 + sha256 + txt
                             records). Confirmation unless --yes.

Profiles:    android-x86 | bliss | bliss16
";

fn cmd_checkpoint_delete(args: &[String]) -> ExitCode {
    let name = match require_name(args, "delete") {
        Ok(n) => n,
        Err(e) => {
            eprintln!("checkpoint {e}");
            return ExitCode::FAILURE;
        }
    };
    let dir = checkpoint_dir();
    if !has_flag(args, "--yes") {
        if !std::io::stdin().is_terminal() {
            eprintln!(
                "checkpoint delete: refusing to delete {name:?} in non-interactive\n\
                 mode without confirmation — rerun with --yes if you really mean it"
            );
            return ExitCode::FAILURE;
        }
        if !confirm(
            &format!("delete checkpoint {name:?} from {}? [y/N]: ", dir.display()),
            false,
        ) {
            println!("delete aborted (no changes)");
            return ExitCode::SUCCESS;
        }
    }
    match delete_checkpoint(&name, &dir) {
        Ok(removed) => {
            println!(
                "checkpoint {name:?} deleted ({} file(s) removed):",
                removed.len()
            );
            for p in &removed {
                println!("  {}", p.display());
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("checkpoint delete FAILED: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The `checkpoint` subcommand: save | list | restore | delete
/// (`--help`/`-h`/`help` print the usage and succeed).
pub fn run_checkpoint(args: &[String]) -> ExitCode {
    if has_flag(args, "--help") || has_flag(args, "-h") {
        print!("{CHECKPOINT_USAGE}");
        return ExitCode::SUCCESS;
    }
    match args.get(1).map(|s| s.as_str()) {
        Some("save") => cmd_checkpoint_save(args),
        Some("list") => cmd_checkpoint_list(args),
        Some("restore") => cmd_checkpoint_restore(args),
        Some("delete") => cmd_checkpoint_delete(args),
        Some("help") => {
            print!("{CHECKPOINT_USAGE}");
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!(
                "checkpoint: unknown action {other:?} (expected save | list | restore | \
                 delete; `checkpoint --help` for usage)"
            );
            ExitCode::FAILURE
        }
        None => {
            eprintln!(
                "checkpoint: action required (save | list | restore | delete); \
                 `zero-sail help` for the full usage"
            );
            ExitCode::FAILURE
        }
    }
}

// ---------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -- SHA-256 -------------------------------------------------------

    #[test]
    fn sha256_standard_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248D6A61D20638B8E5C026930C3E6039A33CE45964FF2167F6ECEDD419DB06C1"
        );
    }

    #[test]
    fn sha256_streaming_matches_single_shot() {
        // 200 bytes across odd chunk boundaries (buffer-fill paths).
        let data: Vec<u8> = (0u32..200).map(|i| (i.wrapping_mul(31) % 256) as u8).collect();
        let whole = sha256_hex(&data);
        let mut h = Sha256::new();
        h.update(&data[..1]);
        h.update(&data[1..63]);
        h.update(&data[63..65]);
        h.update(&data[65..]);
        let streamed: String = h.finalize().iter().map(|b| format!("{b:02X}")).collect();
        assert_eq!(whole, streamed);
        // Byte-at-a-time too (exercises every buflen transition).
        let mut h2 = Sha256::new();
        for b in &data {
            h2.update(&[*b]);
        }
        let byte_streamed: String = h2.finalize().iter().map(|b| format!("{b:02X}")).collect();
        assert_eq!(whole, byte_streamed);
        // 64-byte boundary alignment: exactly-one-block message.
        let block64 = [0xABu8; 64];
        assert_ne!(sha256_hex(&block64), sha256_hex(&block64[..63]));
    }

    #[test]
    fn sha256_file_matches_memory() {
        let dir = scratch_dir("sha256-file");
        let path = dir.join("blob.bin");
        let data: Vec<u8> = (0u8..=255).cycle().take(1000).collect();
        std::fs::write(&path, &data).unwrap();
        assert_eq!(sha256_file_upper(&path).unwrap(), sha256_hex(&data));
        remove_scratch(&dir);
    }

    // -- names / profiles / paths --------------------------------------

    #[test]
    fn checkpoint_name_validation() {
        for ok in ["r4", "post-download-arm64-r4", "my_cp.2", "a"] {
            assert!(valid_checkpoint_name(ok), "{ok}");
        }
        let long = "x".repeat(101);
        for bad in ["", ".", "..", "a.b.", "bad/name", r"bad\name", "has space", "ünïcode", long.as_str()] {
            assert!(!valid_checkpoint_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn profile_and_path_conventions() {
        assert!(valid_profile("android-x86") && valid_profile("bliss") && valid_profile("bliss16"));
        assert!(!valid_profile("Bliss") && !valid_profile("bogus"));
        assert_eq!(
            checkpoint_qcow2_path(Path::new("images/checkpoints"), "r4"),
            PathBuf::from("images/checkpoints/r4.qcow2")
        );
        assert_eq!(
            sha_record_path(Path::new("images/checkpoints/r4.qcow2")),
            PathBuf::from("images/checkpoints/r4.qcow2.sha256")
        );
        assert_eq!(
            txt_record_path(Path::new("images/checkpoints/r4.qcow2")),
            PathBuf::from("images/checkpoints/r4.qcow2.txt")
        );
        assert_eq!(
            profile_from_disk_path(Path::new(r"E:\zero-sail\images\bliss-data.qcow2")),
            Some("bliss")
        );
        assert_eq!(
            profile_from_disk_path(Path::new("images/bliss16-data.qcow2")),
            Some("bliss16")
        );
        assert_eq!(
            profile_from_disk_path(Path::new("images/android-data.qcow2")),
            Some("android-x86")
        );
        assert_eq!(profile_from_disk_path(Path::new("images/other.qcow2")), None);
    }

    #[test]
    fn guest_profiles_carry_name_and_prep_command() {
        // The setup wizard reuses guest_profile; its prepare_command
        // must be the documented prep script per profile.
        let prof = |name: &str| guest_profile(&[String::from("setup"), String::from("--guest"), String::from(name)]);
        assert_eq!(prof("android-x86").name, "android-x86");
        assert_eq!(prof("android-x86").prepare_command, "python scripts/prepare-android.py");
        assert_eq!(prof("bliss").name, "bliss");
        assert_eq!(prof("bliss").prepare_command, "python scripts/prepare-bliss.py");
        assert_eq!(prof("bliss16").name, "bliss16");
        assert_eq!(
            prof("bliss16").prepare_command,
            "python scripts/prepare-bliss.py --version 16"
        );
        assert_eq!(prof("bliss").disk, PathBuf::from("images/bliss-data.qcow2"));
    }

    #[test]
    fn human_sizes_and_utc_formatting() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(2048), "2048 B");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0 MiB");
        assert_eq!(human_size(3 * 1024 * 1024 * 1024 + 512 * 1024 * 1024), "3.50 GiB");
        assert_eq!(format_utc_epoch(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(format_utc_epoch(1_767_225_600), "2026-01-01 00:00:00 UTC");
        // 2026-12-11 is day 345 of 2026 (344 days after Jan 1) — the
        // post-download-r4c checkpoint record's date, for reference.
        assert_eq!(format_utc_epoch(1_796_947_200 + 22 * 3600 + 32 * 60 + 9), "2026-12-11 22:32:09 UTC");
    }

    #[test]
    fn next_command_shape() {
        let dir = PathBuf::from("images/fgo/arm64_v8a");
        let cmd = next_fgo_command("bliss", &dir, 8192, true);
        assert!(cmd.contains("--guest bliss"), "{cmd}");
        assert!(cmd.contains("--apk-dir images/fgo/arm64_v8a"), "{cmd}");
        assert!(cmd.contains("--window"), "{cmd}");
        assert!(cmd.contains("--no-reinstall"), "{cmd}");
        assert!(cmd.contains("--memory 8192"), "{cmd}");
        assert!(!cmd.contains("--accel"), "{cmd}");
        // bliss16: known-working TCG form.
        let cmd16 = next_fgo_command("bliss16", &dir, 8192, false);
        assert!(cmd16.contains("--accel tcg --cpu max"), "{cmd16}");
        assert!(!cmd16.contains("--no-reinstall"), "{cmd16}");
    }

    // -- checkpoint save/list/restore round-trip (scratch disks) --------

    /// Unique scratch dir under target/ (gitignored); caller cleans up.
    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = PathBuf::from("target").join(format!(
            "launcher-scratch-{tag}-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn remove_scratch(dir: &Path) {
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Create a tiny valid qcow2 with qemu-img; None when qemu-img is
    /// unavailable (test skips).
    fn tiny_qcow2(path: &Path) -> Option<()> {
        let img = locate_qemu_img()?;
        let mut cmd = Command::new(&img);
        cmd.args(["create", "-f", "qcow2"]);
        cmd.arg(path);
        cmd.arg("16M");
        let (st, out) = supervisor::run_with_timeout(&mut cmd, Duration::from_secs(60))?;
        assert!(st.success(), "qemu-img create failed: {out}");
        Some(())
    }

    #[test]
    fn checkpoint_save_list_restore_round_trip() {
        // Scratch layout: the checkpoint dir and the synthetic source
        // disk live apart, so `list` only ever sees checkpoint files.
        let root = scratch_dir("roundtrip");
        let dir = root.join("checkpoints");
        let disk = root.join("synthetic-data.qcow2");
        if tiny_qcow2(&disk).is_none() {
            println!("skip: qemu-img not available");
            remove_scratch(&root);
            return;
        }
        // save
        let info = save_checkpoint(&disk, "bliss", "unittest-roundtrip", &dir).unwrap();
        assert_eq!(info.checkpoint, dir.join("unittest-roundtrip.qcow2"));
        assert_eq!(info.profile, "bliss");
        assert_eq!(info.check, "exit=0");
        assert!(info.sha_record.exists() && info.txt_record.exists());
        // duplicate name refused
        let err = save_checkpoint(&disk, "bliss", "unittest-roundtrip", &dir).unwrap_err();
        assert!(err.contains("already exists"), "{err}");
        // invalid name refused
        assert!(save_checkpoint(&disk, "bliss", "bad/name", &dir).is_err());
        // missing disk refused
        assert!(save_checkpoint(&root.join("nope.qcow2"), "bliss", "x1", &dir).is_err());
        // list sees it, verified, profile from the record
        let items = list_checkpoints(&dir, true).unwrap();
        assert_eq!(items.len(), 1);
        let it = &items[0];
        assert_eq!(it.name, "unittest-roundtrip");
        assert_eq!(it.profile.as_deref(), Some("bliss"));
        assert_eq!(it.verified, Some(true));
        assert!(it.created.is_some());
        // mutate the disk, then restore over it
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().append(true).open(&disk).unwrap();
            f.write_all(&[0u8; 4096]).unwrap();
        }
        let mutated = sha256_file_upper(&disk).unwrap();
        assert_ne!(mutated, info.sha256);
        let res = restore_checkpoint(&info.checkpoint, &disk).unwrap();
        assert_eq!(res.backup.as_deref(), Some(root.join("synthetic-data.qcow2.bak").as_path()));
        assert_eq!(sha256_file_upper(&disk).unwrap(), info.sha256);
        assert_eq!(res.check, "exit=0");
        // corrupted checkpoint refused by restore
        std::fs::write(info.checkpoint.with_extension("qcow2.sha256"), "0000\n").unwrap();
        let err = restore_checkpoint(&info.checkpoint, &disk).unwrap_err();
        assert!(err.contains("sha256 mismatch"), "{err}");
        remove_scratch(&root);
    }

    #[test]
    fn list_without_records_and_missing_dir() {
        let dir = scratch_dir("list-empty");
        // Missing dir: empty list, not an error.
        assert!(list_checkpoints(&dir.join("absent"), true).unwrap().is_empty());
        // Bare qcow2 with no sidecars: listed, no record, verify None.
        let disk = dir.join("bare.qcow2");
        std::fs::write(&disk, b"not a real qcow2").unwrap();
        let items = list_checkpoints(&dir, true).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "bare");
        assert_eq!(items[0].profile, None);
        assert_eq!(items[0].recorded_sha, None);
        assert_eq!(items[0].verified, None);
        // --no-verify skips hashing (still None verified).
        let items = list_checkpoints(&dir, false).unwrap();
        assert_eq!(items[0].verified, None);
        remove_scratch(&dir);
    }

    #[test]
    fn flag_value_scans_after_subcommand() {
        let argv = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<String>>();
        assert_eq!(flag_value(&argv(&["setup", "--guest", "bliss"]), "--guest"), Some("bliss"));
        assert_eq!(flag_value(&argv(&["checkpoint", "save", "--name", "x"]), "--name"), Some("x"));
        assert_eq!(flag_value(&argv(&["checkpoint", "restore", "--profile", "bliss16", "--yes"]), "--profile"), Some("bliss16"));
        // Flag without a value / absent flag / value position taken:
        assert_eq!(flag_value(&argv(&["setup", "--guest"]), "--guest"), None);
        assert_eq!(flag_value(&argv(&["setup"]), "--guest"), None);
        // args[0] is the subcommand slot, never a flag value source.
        assert_eq!(flag_value(&argv(&["--guest", "bliss"]), "--guest"), None);
    }

    #[test]
    fn record_field_parsing() {
        let txt = "checkpoint-tool: x\nprofile: bliss\ncreated: 2026-12-11 22:32:09\nnotes:\n";
        assert_eq!(record_field(txt, "profile").as_deref(), Some("bliss"));
        assert_eq!(record_field(txt, "created").as_deref(), Some("2026-12-11 22:32:09"));
        assert_eq!(record_field(txt, "missing"), None);
        assert_eq!(record_field(txt, "notes"), None); // empty value filtered
    }

    // -- CLI validation / help dispatch ----------------------------------

    #[test]
    fn require_profile_and_name_cli_errors() {
        let argv = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<String>>();
        // profile: missing / invalid / valid
        let e = require_profile(&argv(&["checkpoint", "save"]), "save").unwrap_err();
        assert!(e.contains("--profile"), "{e}");
        let e =
            require_profile(&argv(&["checkpoint", "save", "--profile", "bogus"]), "save").unwrap_err();
        assert!(e.contains("unknown profile"), "{e}");
        assert_eq!(
            require_profile(&argv(&["checkpoint", "save", "--profile", "bliss"]), "save").unwrap(),
            "bliss"
        );
        // name: missing / invalid / valid
        let e = require_name(&argv(&["checkpoint", "save"]), "save").unwrap_err();
        assert!(e.contains("--name"), "{e}");
        let e =
            require_name(&argv(&["checkpoint", "save", "--name", "bad/name"]), "save").unwrap_err();
        assert!(e.contains("invalid checkpoint name"), "{e}");
        assert_eq!(
            require_name(&argv(&["checkpoint", "save", "--name", "r4"]), "save").unwrap(),
            "r4"
        );
    }

    #[test]
    fn checkpoint_delete_removes_qcow2_and_records() {
        let root = scratch_dir("delete");
        let dir = root.join("checkpoints");
        std::fs::create_dir_all(&dir).unwrap();
        let name = "unittest-del";
        let qcow2 = checkpoint_qcow2_path(&dir, name);
        std::fs::write(&qcow2, b"not a real qcow2").unwrap();
        std::fs::write(sha_record_path(&qcow2), b"DEADBEEF\n").unwrap();
        std::fs::write(txt_record_path(&qcow2), b"checkpoint-tool: x\n").unwrap();
        let removed = delete_checkpoint(name, &dir).unwrap();
        assert_eq!(removed.len(), 3);
        assert!(!qcow2.exists());
        assert!(!sha_record_path(&qcow2).exists());
        assert!(!txt_record_path(&qcow2).exists());
        // A second delete finds nothing.
        let err = delete_checkpoint(name, &dir).unwrap_err();
        assert!(err.contains("no checkpoint"), "{err}");
        // Invalid name refused.
        assert!(delete_checkpoint("bad/name", &dir).is_err());
        remove_scratch(&root);
    }

    #[test]
    fn help_flags_and_flag_validation() {
        let argv = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<String>>();
        // help exits successfully, touching no state
        assert_eq!(run_checkpoint(&argv(&["checkpoint", "--help"])), ExitCode::SUCCESS);
        assert_eq!(run_checkpoint(&argv(&["checkpoint", "-h"])), ExitCode::SUCCESS);
        assert_eq!(run_checkpoint(&argv(&["checkpoint", "help"])), ExitCode::SUCCESS);
        assert_eq!(run_checkpoint(&argv(&["checkpoint", "delete", "--help"])), ExitCode::SUCCESS);
        assert_eq!(run_setup(&argv(&["setup", "--help"])), ExitCode::SUCCESS);
        assert_eq!(run_setup(&argv(&["setup", "-h"])), ExitCode::SUCCESS);
        // bad/missing flag values fail fast (before any probing or I/O)
        assert_eq!(run_checkpoint(&argv(&["checkpoint", "bogus"])), ExitCode::FAILURE);
        assert_eq!(run_checkpoint(&argv(&["checkpoint"])), ExitCode::FAILURE);
        assert_eq!(run_checkpoint(&argv(&["checkpoint", "delete"])), ExitCode::FAILURE); // --name required
        assert_eq!(
            run_checkpoint(&argv(&["checkpoint", "delete", "--name", "bad/name"])),
            ExitCode::FAILURE
        );
        assert_eq!(run_setup(&argv(&["setup", "--guest", "bogus"])), ExitCode::FAILURE);
        assert_eq!(run_setup(&argv(&["setup", "--guest"])), ExitCode::FAILURE); // value missing
        assert_eq!(run_setup(&argv(&["setup", "--memory", "abc"])), ExitCode::FAILURE);
        assert_eq!(run_setup(&argv(&["setup", "--memory", "0"])), ExitCode::FAILURE);
    }
}