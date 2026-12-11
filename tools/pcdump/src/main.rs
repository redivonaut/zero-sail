//! pcdump: sample userspace RIP/SP/BP + raw stack of threads of a (possibly
//! 32-bit compat) process via ptrace SEIZE/INTERRUPT/GETREGS. Diagnostic aid
//! for the Zero Sail FGO stall investigation: tells us whether a thread spins
//! in guest code, in the translator, or parks, without signals (SIGQUIT dumps
//! crash under Houdini) and without PTRACE_ATTACH (denied in the SELinux
//! shell domain; SEIZE on the leader works).
//!
//! Usage: pcdump <pid> [samples] [delay_ms]
//! Targets: leader + every thread whose comm is "UnityMain", highest-utime
//! first. Prints /proc/<pid>/maps first for host-side symbolization.

use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::time::Duration;

const PTRACE_GETREGS: u32 = 12;
const PTRACE_DETACH: u32 = 17;
const PTRACE_SEIZE: u32 = 0x4206;
const PTRACE_INTERRUPT: u32 = 0x4207;
const __WALL: i32 = 0x4000_0000;

extern "C" {
    fn ptrace(request: u32, pid: i32, addr: usize, data: usize) -> i64;
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
}

/// One libc `ptrace` call; a `-1` return becomes an `Err` carrying the
/// request/tid and the current errno (via `last_os_error`).
fn ptrace_call(req: u32, tid: i32, addr: usize, data: usize) -> Result<i64, String> {
    let r = unsafe { ptrace(req, tid, addr, data) };
    if r == -1 {
        Err(format!(
            "ptrace req={:#x} tid={} errno={}",
            req,
            tid,
            std::io::Error::last_os_error()
        ))
    } else {
        Ok(r)
    }
}

/// (tid, comm, utime_ticks) for every thread of pid.
fn threads(pid: i32) -> Vec<(i32, String, u64)> {
    let mut out = Vec::new();
    let dir = format!("/proc/{pid}/task");
    let Ok(rd) = fs::read_dir(&dir) else { return out };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Ok(tid) = name.parse::<i32>() else { continue };
        let comm = fs::read_to_string(format!("{dir}/{tid}/comm"))
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        // utime = stat field 14; fields after ") " start at field 3.
        let utime = fs::read_to_string(format!("{dir}/{tid}/stat"))
            .ok()
            .and_then(|st| {
                let after = st.rsplit_once(") ")?.1;
                after.split_whitespace().nth(11)?.parse::<u64>().ok()
            })
            .unwrap_or(0);
        out.push((tid, comm, utime));
    }
    out
}

/// Sample one thread once and return the report line (errors are encoded
/// in the line, not propagated): SEIZE the tid, INTERRUPT it, wait for
/// the ptrace stop, GETREGS into a scratch buffer (printed under both
/// 32-bit-compat and 64-bit interpretations; most targets here are
/// 32-bit), read 512 bytes of stack via `/proc/<pid>/mem` from RSP (or
/// ESP), then DETACH. A failed SEIZE returns immediately (nothing to
/// detach); failures after that are appended to the line.
fn sample_once(pid: i32, tid: i32, mem: &mut fs::File) -> String {
    // SEIZE + INTERRUPT + wait for the ptrace-stop notification.
    let seize = ptrace_call(PTRACE_SEIZE, tid, 0, 0);
    if let Err(e) = seize {
        return format!("TID {tid} SEIZE-ERR {e}");
    }
    let _ = ptrace_call(PTRACE_INTERRUPT, tid, 0, 0);
    let mut status = 0i32;
    let w = unsafe { waitpid(tid, &mut status, __WALL) };
    // GETREGS into a generous buffer; 32-bit task -> 17 u32 compat regs at
    // the start (ebx ecx edx esi edi ebp eax ds es fs gs orig_eax eip cs
    // eflags esp ss). 64-bit task -> 27 u64 regs; detect via personality in
    // /proc/<tid>/personality is overkill: most targets here are 32-bit, and
    // we print both interpretations.
    let mut regs = [0u8; 216];
    let greg = ptrace_call(
        PTRACE_GETREGS,
        tid,
        0,
        regs.as_mut_ptr() as usize,
    );
    // Thread state while stopped (should be 't').
    let state = fs::read_to_string(format!("/proc/{pid}/task/{tid}/stat"))
        .ok()
        .and_then(|st| st.rsplit_once(") ").map(|x| x.1.chars().next().unwrap_or('?').to_string()))
        .unwrap_or_default();
    let mut line = match greg {
        Ok(_) => {
            let r32: Vec<u32> = regs[..68]
                .chunks_exact(4)
                .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect();
            let r64: Vec<u64> = regs
                .chunks_exact(8)
                .map(|c| u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]))
                .collect();
            // Stack from the real RSP (64-bit regs layout: rsp=r64[19] even for
            // compat tasks). Guest return addresses live near the top.
            let mut stack_hex = String::new();
            for sp in [r64[19], r32[15] as u64] {
                if sp != 0 && mem.seek(SeekFrom::Start(sp)).is_ok() {
                    let mut buf = vec![0u8; 512];
                    if mem.read_exact(&mut buf).is_ok() {
                        stack_hex = buf
                            .chunks_exact(4)
                            .map(|c| format!("{:08x} ", u32::from_le_bytes([c[0], c[1], c[2], c[3]])))
                            .collect();
                        break;
                    }
                }
            }
            let hex64: Vec<String> = r64.iter().map(|v| format!("{v:#x}")).collect();
            format!(
                "TID {tid} STATE={state} WAIT={w}/{status:#x} R32[12..16]={:#x?} R64={hex64:?} STACK32 {stack_hex}",
                &r32[12..16]
            )
        }
        Err(e) => format!("TID {tid} GETREGS-ERR {e} STATE={state} WAIT={w}/{status:#x}"),
    };
    if w < 0 {
        line.push_str(&format!(
            " (waitpid err {})",
            std::io::Error::last_os_error()
        ));
    }
    match ptrace_call(PTRACE_DETACH, tid, 0, 0) {
        Ok(_) => {}
        Err(e) => line.push_str(&format!(" DETACH-ERR {e}")),
    }
    line
}

/// Usage: `pcdump <pid> [samples] [delay_ms]` (defaults: 10 samples,
/// 150 ms apart; `pid <= 0` prints usage and exits 2). Prints the
/// target's `/proc/<pid>/maps` for host-side symbolization, selects the
/// leader thread plus every `UnityMain` thread sorted by utime
/// descending, then samples each target per round, sleeping between
/// rounds (never after the last). The `/proc/<pid>/mem` handle is
/// opened once and shared by all samples; failure ends the run early.
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let pid: i32 = args.get(1).and_then(|a| a.parse().ok()).unwrap_or(-1);
    let samples: u32 = args.get(2).and_then(|a| a.parse().ok()).unwrap_or(10);
    let delay_ms: u64 = args.get(3).and_then(|a| a.parse().ok()).unwrap_or(150);
    if pid <= 0 {
        eprintln!("usage: pcdump <pid> [samples] [delay_ms]");
        std::process::exit(2);
    }
    println!("PCDUMP-BEGIN pid={pid} samples={samples} delay_ms={delay_ms}");
    if let Ok(maps) = fs::read_to_string(format!("/proc/{pid}/maps")) {
        println!("MAPS-BEGIN\n{maps}MAPS-END");
    }
    // Targets: UnityMain threads (hottest first) + leader.
    let mut ts = threads(pid);
    ts.retain(|(tid, comm, _)| *tid == pid || comm == "UnityMain");
    ts.sort_by_key(|t| std::cmp::Reverse(t.2));
    println!(
        "TARGETS {:?}",
        ts.iter().map(|t| (t.0, t.1.clone(), t.2)).collect::<Vec<_>>()
    );
    let mut mem = match fs::OpenOptions::new().read(true).open(format!("/proc/{pid}/mem")) {
        Ok(f) => f,
        Err(e) => {
            println!("MEM-OPEN-ERR {e}");
            return;
        }
    };
    for i in 0..samples {
        for (tid, comm, _) in &ts {
            let line = sample_once(pid, *tid, &mut mem);
            println!("SAMPLE {i} COMM {comm} {line}");
        }
        if delay_ms > 0 && i + 1 < samples {
            std::thread::sleep(Duration::from_millis(delay_ms));
        }
    }
    println!("PCDUMP-END");
}
