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
  fgo-emu help               This text

With no subcommand, `probe` runs.
";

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
            let mut cfg = QemuConfig {
                accel: probe::run().recommended_accel,
                ..QemuConfig::default()
            };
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
            let binary = supervisor::locate_qemu()
                .map(|info| info.path)
                .unwrap_or_else(|| PathBuf::from("qemu-system-x86_64"));
            println!(
                "{}",
                supervisor::render_command_line(&binary, &cfg.build_args())
            );
            println!("(dry run — nothing was started; guest image/disk args arrive in Phase 2)");
            ExitCode::SUCCESS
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
