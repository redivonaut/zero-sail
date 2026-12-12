# Contributing

Zero Sail is a local research prototype (see [README](README.md)): a Rust
supervisor/launcher that runs Android guests in QEMU and records how far
the Fate/Grand Order (FGO) APK gets. Canonical build/run and layout facts
live in [docs/development.md](docs/development.md) and
[README Usage](README.md#usage) — this page summarises the contributor
rules and links there rather than restating them.

## Build, test, run

```bash
cargo test                    # unit tests (accel selection, QEMU args)
cargo build --release         # release exe (zero-sail.exe; size varies with the build)
cargo run -- probe            # human-readable hardware probe
cargo run -- probe --json     # machine-readable report
cargo run -- check-qemu       # locate QEMU + version
cargo run -- plan             # dry-run: print the QEMU command line
cargo run -- smoke            # spawn QEMU (no guest), QMP check, clean quit
cargo run -- smoke --window   # same, with an SDL window
cargo run -- help             # full CLI usage text
```

Guest runs follow the prep-then-run pattern: run the guest's
`scripts/prepare-*.py` once, then `cargo run -- boot-android [--guest ...]`
or `cargo run -- fgo-test [--guest ... --apk-dir DIR]`. The full command
list (Bliss variants, snapshot examples, `--rounds`) is in
[README Usage](README.md#usage); first-run steps are in
[docs/user-guide.md](docs/user-guide.md); failure signatures are in
[docs/troubleshooting.md](docs/troubleshooting.md).

> **Tip — isolated target dir:** if a live `cargo run` guest session is
> in progress, point concurrent test/build commands at a separate target
> directory (e.g. set `CARGO_TARGET_DIR` to a scratch dir) so they do not
> contend with the running build's `target/`. See
> [docs/development.md](docs/development.md#build-test-run).

## Never run two guests on the same ports or data disk

Do not run two guests at the same time if they would share the default
ports — **4444** (QMP), **5555** (adb hostfwd), **7777** (serial socket) —
or the same data disk (the per-profile `images/*-data.qcow2`). The
second QEMU will fail to bind and/or the two supervisors will drive each
other's guest. Stop the first run cleanly, or use distinct ports/disks.
See [SECURITY.md](SECURITY.md) for why these loopback QMP/serial ports
and the adb hostfwd (bind is build-dependent) are control channels, not
just conveniences.

## Repo layout

| Path | What it is |
|---|---|
| `src/main.rs` | CLI: subcommands, flag parsing, per-subcommand `QemuConfig` defaults, `--guest` profiles. |
| `src/probe.rs` | Phase 0 hardware/OS probe and the unit-tested `recommend_accel()`. |
| `src/supervisor.rs` | QEMU location/args, QMP client, serial socket, adb driving, `boot-linux`/`boot-android`/`fgo-test` flows, data-disk formatter, snapshots, in-harness diagnostics. |
| `src/launcher.rs` | `setup` wizard (prereqs, guest prep, FGO splits) and `checkpoint save/list/restore` commands. |
| `src/vnc_client.rs` | VNC/RFB screendump client (headless-GL captures when QMP `screendump` has no surface). |
| `tools/pcdump/` | Separate small Rust crate: SEIZE-based PC/stack sampler that runs *in the guest*. Not part of the main binary. |
| `scripts/prepare-*.py` | Host-side prep only (manual, before a boot): download/verify/extract guest images and in-guest tools into `images/`. Not invoked by the supervisor; `zero-sail setup` offers to run them via Python. |
| `images/` | All generated/downloaded/user-supplied runtime files (gitignored, below). |
| `target/` | Cargo build output (gitignored). |

Full layout, environment variables (`ZERO_SAIL_QEMU`, `ZERO_SAIL_ADB`),
and code-style notes: [docs/development.md](docs/development.md#repo-layout).

## `images/` policy — never commit user-supplied files

`.gitignore` excludes `/images/` (plus `*.qcow2`, `*.img`, `*.iso`,
`userdata*/`, `*.log`, `__pycache__/`, `target/`). Concretely:

- Guest ISOs, extracted kernels/initrds, data disks, the Houdini sfs,
  and all run outputs (serial logs, screendumps, logcat/smaps/PC/strace
  captures) live under `images/` and are **never committed**.
- FGO splits are **user-supplied only**: Zero Sail never downloads or
  bundles them, and they must never be committed. They sit under
  `images/fgo/` locally (see [README Non-goals](README.md#non-goals)).

If `git status` shows anything under `images/` or a stray `*.iso` /
`*.qcow2`, do not stage it.

## Terminology: Rank, not Tier

Use the **Rank** scale (S / A / C / B / D / EX) defined in
[README](README.md#rank-scale-what-done-means-for-research). The letters
were formerly called tiers; do not reintroduce "Tier" wording in code,
docs, issues, or commit messages.

Record results exactly as observed, modifiers included (`+` = milestone
fully completed, `−` = milestone entered but not achieved). Current results
are in the [README Phase 4 table](README.md#phase-4-results-so-far): Rank B
and Rank D were reached on Bliss 16 under TCG (2026-12-11), and Rank EX on
Bliss 15 arm64/WHPX. Do not claim more without screendump/logcat evidence.

## Keeping the README current (required)

**Update README.md on commits/major changes.** Any change that alters
commands, guest profiles, results, blockers, or project status must land
with the corresponding README update in the same change — the README is
the canonical record of results (Phase 4 table, rank scale, usage), and
the docs link to it instead of duplicating it. If a behaviour change
also affects a docs page, update that page in the same change too.

## Pull-request expectations

- `cargo test` is green (unit tests cover accel selection and QEMU
  args; see [docs/development.md](docs/development.md#code-style-notes-evident-from-the-tree)).
- Docs are updated together with the code: README first for
  results/status/command changes, plus any affected page under `docs/`.
- No `images/`, APKs, ISOs, disk images, or run captures in the diff
  (see the `images/` policy above).
- No two guests on the same ports (4444/5555/7777) or same data disk in
  any test evidence you attach — and say which `CARGO_TARGET_DIR`, if
  any, you used for concurrent builds.
- Report guest results using Rank terminology, with the guest profile,
  accel/CPU/memory/smp, and the exact command line (the bug-report
  template in `.github/ISSUE_TEMPLATE/bug_report.md` lists the evidence
  that is useful).
- Security-relevant changes: read [SECURITY.md](SECURITY.md) first —
  the loopback QMP/serial and adb hostfwd control channels are the threat
  surface (adb hostfwd bind is build-dependent).

## See also

- [README](README.md) — status, Phase 4 results, rank scale, usage.
- [Development](docs/development.md) — build/test/run, layout, env vars.
- [User guide](docs/user-guide.md) — clean-Windows first run.
- [Troubleshooting](docs/troubleshooting.md) — known failure signatures.
- [Compatibility](docs/compatibility.md) — tested versions and guest matrix.
- [Security](SECURITY.md) — local threat model and reporting.
