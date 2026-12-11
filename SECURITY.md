# Security

Zero Sail is a local research tool, not a hardened sandbox and not a
multi-user service. This page states that threat model honestly so
nobody exposes it by accident. Project scope and non-goals are in
[README](README.md#non-goals).

## Threat model

### Localhost control channels — any local process can drive the VM

A running guest is controlled over three TCP channels. QMP and the
serial socket are bound explicitly to loopback (`127.0.0.1`); the adb
channel is driven from the host via loopback but its hostfwd bind
depends on the QEMU build (see note below):

| Channel | Default | What it does |
|---|---|---|
| QMP (QEMU Monitor Protocol) | `tcp:127.0.0.1:4444` | Screendump, `savevm`/snapshot, ACPI powerdown, `quit` — full VM control. |
| Serial socket | `127.0.0.1:7777` | Bidirectional guest console; on Android-x86 9 the harness types root-shell setup commands into it. |
| adb hostfwd | `127.0.0.1:5555` | `adb` shell/install/logcat/input taps into the guest. |

QMP and the serial socket are emitted with an explicit `127.0.0.1`
host (`src/supervisor.rs`, `QemuConfig::build_args`); the adb channel
is driven from the host as `adb -s 127.0.0.1:5555` over QEMU user-mode
hostfwd (`hostfwd=tcp::<port>-10.0.2.15:5555` in the same function —
note the emitted argument carries no explicit host bind address, so
confirm which interface your QEMU build binds the forwarded port to,
e.g. with `netstat`, before trusting it on a shared machine — on the
reference host it listens on `0.0.0.0`).

**Accepted risk:** there is no authentication on any of these channels.
Any local process running as you (or able to reach loopback) can
control or kill the VM, read screendumps, and read guest traffic —
including anything the guest receives. This is accepted for a local
research prototype. Do not expose ports 4444/5555/7777 externally
(no port-forwarding, no `0.0.0.0` binds, no tunnelling to untrusted
networks), and do not run Zero Sail on a machine where untrusted
local users/processes are in the threat model. The guest itself sits
behind QEMU user-mode networking (NAT, guest statically at
`10.0.2.15`); on the host side the QMP and serial listeners are
loopback-only by construction, while the adb hostfwd listener's bind
is build-dependent (observed `0.0.0.0` on the reference host) — check
with `netstat` and firewall accordingly if the machine is shared.

Physical/host compromise is out of scope — if an attacker already runs
code as your user, they do not need the VM.

### The guest is untrusted-ish

The guest runs downloaded APKs (your own FGO splits) under emulation,
through in-guest ARM translation layers (Houdini / `ndk_translation`).
Treat guest code as untrusted: it executes with root inside the guest,
and guest/host boundary bugs in QEMU, the translation layers, or the
guest image are not Zero Sail's to fix. Run only splits/images you
have sourced yourself, keep QEMU current from its official source,
and do not point the guest at sensitive accounts or networks you
would not expose to an emulator — emulators are unsupported by the
publisher (see [README Non-goals](README.md#non-goals)). Zero Sail
itself does not bypass Play Integrity/anti-tamper and does not modify
the game.

### Data you generate locally

Run outputs under `images/` (gitignored, never committed) can contain
screendumps, logcat, and account/session material from your own game
install. Treat `images/fgo-test/fgo-logcat.txt` and screendumps as
private: redact account tokens before pasting excerpts into an issue
(see `.github/ISSUE_TEMPLATE/bug_report.md`).

## Reporting a vulnerability

Please report suspected vulnerabilities privately via **GitHub
Security Advisories on this repo** (the repository's "Security" tab →
"Report a vulnerability" / private vulnerability reporting), rather
than opening a public issue. No contact email is published here — if
private reporting is unavailable in your fork/view, open a public
issue saying only that you wish to report a security concern, without
technical detail, and a maintainer will arrange a private channel.

Useful (non-sensitive) context for a report: host OS, QEMU version
(`cargo run -- check-qemu` output), adb version, guest profile,
accel/CPU/memory/smp, and the exact command line that reproduced the
problem. Do not attach APKs, ISOs, disk images, or unredacted logs.

## Out of scope

- Exploiting or bypassing Play Integrity, anti-cheat, or publisher
  anti-tamper; redistributing FGO or Android images.
- Vulnerabilities in QEMU, guest images, Houdini/`ndk_translation`,
  or the FGO APK itself — please report those upstream (QEMU security
  process, image vendor, or the publisher respectively). If a Zero
  Sail configuration choice makes such a vulnerability reachable from
  the network, that part *is* in scope for a report here.
- Attacks that already require local code execution as the host user
  (see the accepted risk above).
