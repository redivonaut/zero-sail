//! Phase 0: hardware / OS probe.
//!
//! Answers, on the host machine: OS + arch, CPU virtualization capability
//! (via CPUID directly — WMI's SLAT fields are unreliable on AMD once a
//! hypervisor is present), memory, disks, and which QEMU accelerator to use.

use serde::Serialize;
use sysinfo::{Disks, System};

/// One host disk/volume as reported by sysinfo (kind may be enriched on
/// Windows; see `enrich_disk_kinds`).
#[derive(Debug, Serialize)]
pub struct DiskInfo {
    /// Mount point (e.g. drive letter / path) as sysinfo reports it.
    pub mount: String,
    /// Volume/device name as sysinfo reports it.
    pub name: String,
    /// sysinfo DiskKind: "SSD", "HDD", or "Unknown". A big HDD must not win
    /// over a smaller SSD for VM image placement — builds and guest I/O
    /// are far too latency-sensitive for spinning disks.
    pub kind: String,
    /// Total capacity in bytes (sysinfo total space).
    pub total_bytes: u64,
    /// Free space in bytes (sysinfo available space).
    pub free_bytes: u64,
}

/// Full host probe result: OS/CPU/virtualization facts, memory, ranked
/// disks, the recommended QEMU accelerator, and human-readable notes.
/// Serialized as-is by `probe --json`.
#[derive(Debug, Serialize)]
pub struct ProbeReport {
    /// `std::env::consts::OS` ("windows" / "linux" / "macos" / ...).
    pub os: String,
    /// sysinfo OS name; empty if unavailable.
    pub os_name: String,
    /// sysinfo OS version; empty if unavailable.
    pub os_version: String,
    /// `std::env::consts::ARCH` (e.g. "x86_64" / "aarch64").
    pub arch: String,
    /// Brand string of the first logical CPU (trimmed); empty if none.
    pub cpu_brand: String,
    /// Number of logical CPUs sysinfo enumerated.
    pub logical_cpus: usize,
    /// CPUID.01H:ECX[31] — a hypervisor is already running (e.g. VBS/Hyper-V on Windows).
    pub hypervisor_present_cpuid: bool,
    /// AMD SVM (CPUID Fn8000_0001_ECX[2]) or Intel VMX (CPUID.01H:ECX[5]);
    /// the value is whether either bit is set. Always `Some` on x86_64;
    /// `None` only on non-x86_64 builds, where CPUID is not probed at all.
    pub hardware_virtualization: Option<bool>,
    /// AMD nested paging (CPUID Fn8000_000A_EDX[0]). Intel EPT is not probed here.
    pub nested_paging_amd: Option<bool>,
    /// Where the virt/SLAT values came from: "cpuid", or
    /// "inferred-running-hypervisor" when a hypervisor is masking CPUID
    /// (a running Windows hypervisor/VBS itself requires hardware virt + SLAT).
    pub hardware_virtualization_source: String,
    /// Total physical RAM in bytes (sysinfo).
    pub total_memory_bytes: u64,
    /// Currently available RAM in bytes (sysinfo); drives the low-RAM note.
    pub available_memory_bytes: u64,
    /// Disks ranked best-first for VM images: SSDs before HDDs before
    /// unknown kind, then most free space first (see `run`).
    pub disks: Vec<DiskInfo>,
    /// Output of `recommend_accel` for this host (e.g. "whpx" / "kvm" /
    /// "hvf" / "tcg").
    pub recommended_accel: String,
    /// Human-readable warnings/observations (hypervisor present, virt
    /// inferred, low RAM, preferred disk, TCG fallback). May be empty.
    pub notes: Vec<String>,
}

#[cfg(target_arch = "x86_64")]
fn cpuid(leaf: u32, subleaf: u32) -> (u32, u32, u32, u32) {
    // __cpuid_count is safe to call with any leaf/subleaf values;
    // unsupported leaves return zeros on real hardware.
    let r = core::arch::x86_64::__cpuid_count(leaf, subleaf);
    (r.eax, r.ebx, r.ecx, r.edx)
}

#[cfg(target_arch = "x86_64")]
fn cpu_virtualization() -> (bool, Option<bool>, Option<bool>) {
    let (_eax, _ebx, ecx1, _edx1) = cpuid(1, 0);
    let hypervisor_present = ecx1 & (1 << 31) != 0;
    let vmx = ecx1 & (1 << 5) != 0;

    let (max_ext, _b, _c, _d) = cpuid(0x8000_0000, 0);
    let mut svm = None;
    let mut nested_paging = None;
    if max_ext >= 0x8000_0001 {
        let (_a, _b, ecx_ext, _d) = cpuid(0x8000_0001, 0);
        svm = Some(ecx_ext & (1 << 2) != 0);
    }
    if max_ext >= 0x8000_000A {
        let (_a, _b, _c, edx_svm) = cpuid(0x8000_000A, 0);
        nested_paging = Some(edx_svm & 1 != 0);
    }
    (hypervisor_present, Some(vmx || svm.unwrap_or(false)), nested_paging.or(svm))
}

#[cfg(not(target_arch = "x86_64"))]
fn cpu_virtualization() -> (bool, Option<bool>, Option<bool>) {
    (false, None, None)
}

/// sysinfo's disk kind is often "Unknown" on Windows. Enrich it by joining,
/// via CIM: drive letter -> partition -> physical disk -> PhysicalDisk
/// media type (authoritative SSD/HDD). Best-effort: any failure leaves the
/// sysinfo values untouched.
#[cfg(windows)]
fn enrich_disk_kinds(disks: &mut [DiskInfo]) {
    const SCRIPT: &str = r##"$media = @{}; Get-PhysicalDisk | ForEach-Object { $media[$_.FriendlyName.Trim()] = $_.MediaType }; $modelByIndex = @{}; Get-CimInstance Win32_DiskDrive | ForEach-Object { $modelByIndex[[int]$_.Index] = $_.Model.Trim() }; Get-CimInstance Win32_LogicalDiskToPartition | ForEach-Object { $part = $_.Antecedent.DeviceID; $drive = $_.Dependent.DeviceID; if ($part -match 'Disk #(\d+),') { $model = $modelByIndex[[int]$Matches[1]]; $kind = $media[$model]; if ($kind) { "$drive`t$kind" } } }"##;
    let mut cmd = std::process::Command::new("powershell");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT]);
    // Bounded (10 s) via the supervisor's timeout runner, which also
    // applies CREATE_NO_WINDOW on Windows: a hung CIM query must not
    // stall every subcommand's startup (the old unbounded `.output()`
    // could hang forever). Best-effort as before: any failure or
    // non-zero exit leaves the disk kinds untouched.
    let Some((status, text)) =
        crate::supervisor::run_with_timeout(&mut cmd, std::time::Duration::from_secs(10))
    else {
        return;
    };
    if !status.success() {
        return;
    }
    let mut by_mount: std::collections::HashMap<String, String> = Default::default();
    for line in text.lines() {
        let mut fields = line.split('\t');
        if let (Some(drive), Some(kind)) = (fields.next(), fields.next()) {
            let kind = kind.trim().to_uppercase();
            if kind == "SSD" || kind == "HDD" {
                by_mount.insert(drive.trim().to_uppercase(), kind);
            }
        }
    }
    for d in disks.iter_mut() {
        let key = d.mount.trim_end_matches('\\').to_ascii_uppercase();
        if let Some(kind) = by_mount.get(&key) {
            d.kind = kind.clone();
        }
    }
}

#[cfg(not(windows))]
fn enrich_disk_kinds(_disks: &mut [DiskInfo]) {}

/// Pick the QEMU accelerator for this host. Pure function — unit-tested.
///
/// Mapping: Windows x86_64 with hardware virt -> "whpx"; Linux
/// x86_64/aarch64 with hardware virt -> "kvm"; macOS aarch64 -> "hvf"
/// (native ARM64 guest via Hypervisor.framework, virt flag not checked);
/// macOS x86_64 with hardware virt -> "hvf". Everything else (including
/// any host without a detected hardware-virt path) falls back to "tcg"
/// (software emulation).
pub fn recommend_accel(os: &str, arch: &str, has_hardware_virt: bool) -> &'static str {
    match (os, arch) {
        ("windows", "x86_64") if has_hardware_virt => "whpx",
        ("linux", "x86_64") | ("linux", "aarch64") if has_hardware_virt => "kvm",
        // Apple Silicon hosts an ARM64 guest natively via Hypervisor.framework.
        ("macos", "aarch64") => "hvf",
        ("macos", "x86_64") if has_hardware_virt => "hvf",
        _ => "tcg",
    }
}

/// Whether hardware virtualization counts as present for `recommend_accel`:
/// a running hypervisor proves it (the CPUID virt bits are masked while one
/// runs; see `run`), otherwise the raw CPUID virt bit decides. Shared by
/// `run` and `recommended_accel_only` so the two derivations cannot drift.
fn has_hardware_virt(hypervisor_present: bool, cpuid_virt: Option<bool>) -> bool {
    hypervisor_present || cpuid_virt.unwrap_or(false)
}

/// Recommended accelerator without the full probe: compile-time OS/arch plus
/// the CPUID virtualization check only — no `System::new_all`, no disk
/// enumeration, and no Windows PowerShell/CIM enrichment (`enrich_disk_kinds`
/// stays exclusive to `run`, i.e. the `probe` subcommand). Every other
/// subcommand needs only this string for its default `--accel`.
///
/// Replicates `run`'s derivation exactly: `cpu_virtualization` reports a
/// running hypervisor as present, which `has_hardware_virt` counts as
/// hardware virtualization available; on non-x86_64 the CPUID helper
/// returns `None`, so the result falls back per `recommend_accel` (e.g.
/// macOS aarch64 still yields "hvf", linux aarch64 yields "tcg").
pub fn recommended_accel_only() -> String {
    let (hypervisor_present, cpuid_virt, _cpuid_nested) = cpu_virtualization();
    recommend_accel(
        std::env::consts::OS,
        std::env::consts::ARCH,
        has_hardware_virt(hypervisor_present, cpuid_virt),
    )
    .to_string()
}

/// Collect the full probe report: sysinfo OS/CPU/memory/disks, direct
/// CPUID virtualization bits, the hypervisor-present inference, Windows
/// disk-kind enrichment, disk ranking (SSD, then HDD, then unknown;
/// most free space first within a kind), the recommended accelerator,
/// and advisory notes. On non-x86_64 builds CPUID is not probed, so the
/// virt fields are `false`/`None` with source "cpuid".
pub fn run() -> ProbeReport {
    let sys = System::new_all();
    let os = std::env::consts::OS.to_string();
    let arch = std::env::consts::ARCH.to_string();

    let (hypervisor_present, cpuid_virt, cpuid_nested) = cpu_virtualization();
    // A running hypervisor masks the virt-extension bits in CPUID (observed
    // on Windows/VBS: SVM reads false on a Ryzen while VBS is up). Presence
    // of the hypervisor itself proves hardware virtualization + SLAT, since
    // it could not be running otherwise — report that honestly as inferred.
    let (hardware_virt, nested_paging, virt_source) = if hypervisor_present {
        (
            Some(true),
            Some(true),
            "inferred-running-hypervisor",
        )
    } else {
        (cpuid_virt, cpuid_nested, "cpuid")
    };
    let has_virt = has_hardware_virt(hypervisor_present, cpuid_virt);

    let mut disks: Vec<DiskInfo> = Disks::new_with_refreshed_list()
        .iter()
        .map(|d| DiskInfo {
            mount: d.mount_point().to_string_lossy().into_owned(),
            name: d.name().to_string_lossy().into_owned(),
            kind: format!("{:?}", d.kind()),
            total_bytes: d.total_space(),
            free_bytes: d.available_space(),
        })
        .collect();
    enrich_disk_kinds(&mut disks);
    // Prefer SSDs over HDDs, then most free space.
    let kind_rank = |kind: &str| match kind {
        "SSD" => 0,
        "HDD" => 1,
        _ => 2,
    };
    disks.sort_by(|a, b| {
        kind_rank(&a.kind)
            .cmp(&kind_rank(&b.kind))
            .then_with(|| b.free_bytes.cmp(&a.free_bytes))
    });

    let total_memory_bytes = sys.total_memory();
    let available_memory_bytes = sys.available_memory();
    let recommended_accel = recommend_accel(&os, &arch, has_virt).to_string();

    let mut notes = Vec::new();
    if os == "windows" && hypervisor_present {
        notes.push(
            "Windows hypervisor already present (VBS/Hyper-V). Verify the WHP feature \
             elevated: Get-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform"
                .to_string(),
        );
    }
    if virt_source == "inferred-running-hypervisor" {
        notes.push(
            "CPUID virt bits are masked while a hypervisor runs; hardware virtualization \
             and SLAT (nested paging) inferred from the running hypervisor, not CPUID."
                .to_string(),
        );
    }
    if available_memory_bytes < 4 * 1024 * 1024 * 1024 {
        notes.push(
            "Free RAM is low (<4 GiB): free memory or reboot before allocating a guest."
                .to_string(),
        );
    }
    if let Some(preferred) = disks.first() {
        notes.push(format!(
            "Preferred disk for VM images: {} ({}, {:.1} GiB free) — SSDs rank before HDDs.",
            preferred.mount,
            preferred.kind,
            preferred.free_bytes as f64 / 1073741824.0
        ));
    }
    if recommended_accel == "tcg" {
        notes.push(
            "No hardware virtualization path detected; QEMU will fall back to slow TCG emulation."
                .to_string(),
        );
    }

    ProbeReport {
        os,
        // sysinfo 0.30 exposes these as associated functions, not methods.
        os_name: System::name().unwrap_or_default(),
        os_version: System::os_version().unwrap_or_default(),
        arch,
        cpu_brand: sys
            .cpus()
            .first()
            .map(|c| c.brand().trim().to_string())
            .unwrap_or_default(),
        logical_cpus: sys.cpus().len(),
        hypervisor_present_cpuid: hypervisor_present,
        hardware_virtualization: hardware_virt,
        nested_paging_amd: nested_paging,
        hardware_virtualization_source: virt_source.to_string(),
        total_memory_bytes,
        available_memory_bytes,
        disks,
        recommended_accel,
        notes,
    }
}

/// Print a probe report in the human-readable format used by the
/// `probe` subcommand (without `--json`): OS/CPU/virt/RAM lines, the
/// recommended accelerator, the ranked disk list, and any notes.
pub fn print_human(r: &ProbeReport) {
    println!("== zero-sail hardware probe ==");
    println!("OS:            {} {} ({})", r.os_name, r.os_version, r.os);
    println!("Arch:          {}", r.arch);
    println!("CPU:           {} ({} logical)", r.cpu_brand, r.logical_cpus);
    println!(
        "Hypervisor already present (CPUID): {}",
        r.hypervisor_present_cpuid
    );
    println!(
        "Hardware virtualization (SVM/VMX): {:?} (via {})",
        r.hardware_virtualization, r.hardware_virtualization_source
    );
    println!(
        "SLAT / AMD nested paging:          {:?}",
        r.nested_paging_amd
    );
    println!(
        "RAM:           {:.1} GiB total, {:.1} GiB available",
        r.total_memory_bytes as f64 / 1073741824.0,
        r.available_memory_bytes as f64 / 1073741824.0
    );
    println!("Recommended QEMU accel: {}", r.recommended_accel);
    println!("Disks (SSDs first, then by free space):");
    for d in &r.disks {
        println!(
            "  {:<6} {:<8} {:<24} {:.1} GiB free / {:.1} GiB total",
            d.mount,
            d.kind,
            d.name,
            d.free_bytes as f64 / 1073741824.0,
            d.total_bytes as f64 / 1073741824.0
        );
    }
    if !r.notes.is_empty() {
        println!("Notes:");
        for n in &r.notes {
            println!("  - {n}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{has_hardware_virt, recommend_accel};

    #[test]
    fn accel_selection() {
        assert_eq!(recommend_accel("windows", "x86_64", true), "whpx");
        assert_eq!(recommend_accel("windows", "x86_64", false), "tcg");
        assert_eq!(recommend_accel("linux", "x86_64", true), "kvm");
        assert_eq!(recommend_accel("linux", "aarch64", true), "kvm");
        assert_eq!(recommend_accel("macos", "aarch64", false), "hvf");
        assert_eq!(recommend_accel("macos", "x86_64", true), "hvf");
        assert_eq!(recommend_accel("macos", "x86_64", false), "tcg");
        assert_eq!(recommend_accel("freebsd", "x86_64", true), "tcg");
    }

    #[test]
    fn hardware_virt_inference() {
        // A running hypervisor proves hardware virt even when the CPUID
        // virt bits are masked (None) or read false.
        assert!(has_hardware_virt(true, Some(false)));
        assert!(has_hardware_virt(true, None));
        assert!(has_hardware_virt(false, Some(true)));
        assert!(!has_hardware_virt(false, Some(false)));
        assert!(!has_hardware_virt(false, None));
    }
}
