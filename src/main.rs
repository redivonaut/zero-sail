mod probe;
mod supervisor;

use std::path::PathBuf;
use std::process::ExitCode;
use supervisor::QemuConfig;

const USAGE: &str = "\
fgo-emu — research prototype: run FGO under QEMU from Rust

USAGE:
  fgo-emu probe [--json]     Hardware/OS probe; recommends a QEMU accelerator
  fgo-emu check-qemu         Locate qemu-system-x86_64 and print its version
  fgo-emu plan [--accel A] [--memory MB] [--smp N]
                             Print the QEMU command line that would be run (dry run)
  fgo-emu smoke [--accel A] [--memory MB] [--smp N]
                             Spawn QEMU (no guest), QMP status check, clean quit
  fgo-emu boot-linux [--kernel P] [--initrd P] [--serial-log P] [--append S]
                             [--timeout SECS] [--accel A] [--memory MB] [--smp N]
                             Boot tiny Linux guest; PASS iff its init prints
                             the success marker to the serial log (Phase 2a).
                             Defaults: images/vmlinuz-virt,
                             images/initramfs-busybox.cpio.gz (prepare with
                             `python scripts/prepare-linux-smoke.py`)
  fgo-emu help               This text

With no subcommand, `probe` runs.
";

/// Parse `--accel`, `--memory`, `--smp` flags (args[0] is the subcommand).
fn parse_config_args(args: &[String], mut cfg: QemuConfig) -> QemuConfig {
    let mut i = 1;
    while i < args.len() {
        let next = args.get(i + 1);
        match args[i].as_str() {
            "--accel" => {
                if let Some(v) = next {
                    cfg.accel = v.clone();
                }
                i += 1;
            }
            "--memory" => {
                if let Some(v) = next {
                    cfg.memory_mb = v.parse().unwrap_or(cfg.memory_mb);
                }
                i += 1;
            }
            "--smp" => {
                if let Some(v) = next {
                    cfg.smp = v.parse().unwrap_or(cfg.smp);
                }
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }
    cfg
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("probe");

    match cmd {
        "probe" => {
            let report = probe::run();
            if args.iter().any(|a| a == "--json") {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).expect("report serializes")
                );
            } else {
                probe::print_human(&report);
            }
            ExitCode::SUCCESS
        }
        "check-qemu" => match supervisor::locate_qemu() {
            Some(info) => {
                println!("Found QEMU: {}", info.path.display());
                println!("{}", info.version_line);
                ExitCode::SUCCESS
            }
            None => {
                eprintln!("qemu-system-x86_64 not found.");
                eprintln!("Install QEMU:");
                eprintln!("  Windows : https://www.qemu.org/download/#windows (add C:\\Program Files\\qemu to PATH, or set FGO_EMU_QEMU)");
                eprintln!("  Linux   : apt install qemu-system-x86");
                eprintln!("  macOS   : brew install qemu");
                ExitCode::FAILURE
            }
        },
        "plan" => {
            let cfg = parse_config_args(
                &args,
                QemuConfig {
                    accel: probe::run().recommended_accel,
                    ..QemuConfig::default()
                },
            );
            let binary = supervisor::locate_qemu()
                .map(|info| info.path)
                .unwrap_or_else(|| PathBuf::from("qemu-system-x86_64"));
            println!(
                "{}",
                supervisor::render_command_line(&binary, &cfg.build_args())
            );
            println!("(dry run — nothing was started; use `smoke` or `boot-linux` to actually run QEMU)");
            ExitCode::SUCCESS
        }
        "smoke" => {
            let cfg = parse_config_args(
                &args,
                QemuConfig {
                    accel: probe::run().recommended_accel,
                    ..QemuConfig::default()
                },
            );
            match supervisor::run_smoke(&cfg) {
                Ok(summary) => {
                    println!("{summary}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("smoke FAILED: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        "boot-linux" => {
            let mut cfg = QemuConfig {
                accel: probe::run().recommended_accel,
                memory_mb: 1024,
                smp: 1,
                no_reboot: true,
                kernel: Some(PathBuf::from("images/vmlinuz-virt")),
                initrd: Some(PathBuf::from("images/initramfs-busybox.cpio.gz")),
                append: Some(
                    "console=ttyS0,115200 earlyprintk=serial,ttyS0,115200 panic=-1 loglevel=7"
                        .to_string(),
                ),
                serial_log: Some(PathBuf::from("images/linux-boot.log")),
                ..QemuConfig::default()
            };
            cfg = parse_config_args(&args, cfg);
            let mut timeout_secs: u64 = 60;
            let mut i = 1;
            while i < args.len() {
                let next = args.get(i + 1);
                match args[i].as_str() {
                    "--timeout" => {
                        if let Some(v) = next {
                            timeout_secs = v.parse().unwrap_or(timeout_secs);
                        }
                        i += 1;
                    }
                    "--kernel" => {
                        if let Some(v) = next {
                            cfg.kernel = Some(PathBuf::from(v));
                        }
                        i += 1;
                    }
                    "--initrd" => {
                        if let Some(v) = next {
                            cfg.initrd = Some(PathBuf::from(v));
                        }
                        i += 1;
                    }
                    "--serial-log" => {
                        if let Some(v) = next {
                            cfg.serial_log = Some(PathBuf::from(v));
                        }
                        i += 1;
                    }
                    "--append" => {
                        if let Some(v) = next {
                            cfg.append = Some(v.clone());
                        }
                        i += 1;
                    }
                    _ => {}
                }
                i += 1;
            }
            match supervisor::run_linux_boot(
                &cfg,
                std::time::Duration::from_secs(timeout_secs),
            ) {
                Ok(summary) => {
                    println!("{summary}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("boot-linux FAILED: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        "help" | "-h" | "--help" => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("unknown subcommand: {other}\n\n{USAGE}");
            ExitCode::FAILURE
        }
    }
}
