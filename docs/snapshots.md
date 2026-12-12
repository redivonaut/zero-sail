# Snapshots

Zero Sail captures internal qcow2 VM snapshots (**RAM + device + disk**
state on the guest's data disk) and can restore one instead of
cold-booting. There are seven flags, all parsed in `src/main.rs` and
implemented in `src/supervisor.rs`:

| Flag | Kind | When it acts |
|---|---|---|
| `--snapshot-after-boot <tag>` | Supervisor hook (no QEMU arg) | After `sys.boot_completed=1` plus a 20 s settle, `savevm <tag>` runs. In `fgo-test` the point is after boot/keyguard/`adb root`, **before** install. |
| `--loadvm <tag>` | QEMU startup arg (`-loadvm <tag>`) | Restores the tagged snapshot instead of cold-booting. Fails fast before spawn if `qemu-img snapshot -l` does not list the tag on the data disk. |
| `--snapshot-before-shutdown <tag>` | Supervisor hook (no QEMU arg) | `savevm <tag>` just before final shutdown — an end-of-run checkpoint (e.g. post-download state), with no settle wait. |
| `--skip-install` (`fgo-test` only) | Supervisor hook (no QEMU arg) | Resume mode for `--loadvm`: skips `install-multiple`, the Houdini sfs push/wait, the snapshot-after-boot capture, and the monkey launch, so a restored already-running app (e.g. mid-download) is shepherded by the drive/late phases instead of being killed and relaunched. The restored logcat is preserved to `fgo-logcat-restored.txt` before the usual enlarge+clear, scoping end-of-run classification to the resumed epoch. `pm path` still verifies the package is present in the snapshot. |
| `--no-reinstall` (`fgo-test` only) | Supervisor hook (no QEMU arg) | Install-skip for an operator-asserted persistent disk: only `adb install-multiple` is skipped — the `pm path`/package-version verify, Houdini push, bridge wait, and monkey launch all still run (unlike `--skip-install`, nothing is resumed). `--skip-install` dominates when both are given. |
| `--setprop KEY=VALUE` (`fgo-test` only, repeatable) | Supervisor hook (no QEMU arg) | Batched `adb setprop` immediately before launch (after the bridge wait). Affects only late-bound prop readers (app-startup/zygote-fork); early/boot-time props (`ro.*`, zygote/system_server-init values) need cmdline or reboot channels instead. Malformed entries (no `=`) are ignored with a note. |
| `--launch-unity-extra "ARGS"` (`fgo-test` only) | Supervisor hook (no QEMU arg) | Launch via `am start -e unity "ARGS"` instead of monkey (e.g. Unity player args like `-screen-quality`). Ignored under `--skip-install` (resume never relaunches). |

Capture uses `savevm` sent as an HMP command over QMP
(`human-monitor-command`), because the proper QMP snapshot-save is an
async job needing blockdev node names that this project's `-drive`
lines do not set (rationale in the `save_snapshot` doc comment). The
QMP read timeout is raised to 300 s for capture, since `savevm`
pauses the guest while it writes multi-GiB VM state.

## Tag discipline: encode the tuple

Restore requires the **same accel/cpu/smp/memory/machine tuple** as
the capture run (`QemuConfig` doc comment in `supervisor.rs`; the
`--loadvm` missing-tag error says the same). The harness checks only
that the tag exists on the disk — matching the tuple is the operator's
responsibility, so encode it in the tag name, as in the README
example `bliss16-tcg-max-smp4-8192`:

```bash
cargo run -- boot-android --guest bliss16 --accel tcg --cpu max --memory 8192 --smp 4 --timeout 900 --snapshot-after-boot bliss16-tcg-max-smp4-8192
cargo run -- boot-android --guest bliss16 --accel tcg --cpu max --memory 8192 --smp 4 --timeout 300 --loadvm bliss16-tcg-max-smp4-8192
```

## What restore does to the disk

Restoring reverts RAM **and disk** to the snapshot point. Work done
after that point — installs, downloads — is discarded and must be
redone (README). In other words, an after-boot snapshot saves boot
time, not game progress. The before-shutdown hook is the exception in
intent: it checkpoints at the *end* of a run, so restoring it reverts
the disk to that checkpoint (e.g. post-download state) instead.

## Measured numbers (Bliss 16, TCG)

From the README-recorded measurement on Bliss 16 under TCG:

- Cold boot to `sys.boot_completed=1`: **~3 min**.
- Restore of the boot snapshot to `boot_completed=1`: **`waited 26s`**.
- Boot snapshot VM state on the data qcow2: **5.81 GiB**.

Cold-boot milestones measured separately with an external adb watcher
polling `getprop sys.boot_completed` every 15 s (2026‑12‑11, Bliss 16
TCG): adbd first answered a shell command **2m10s** after QEMU start
(`sys.boot_completed` still empty), and `boot_completed=1` was observed
by **≤3m14s**. The logo/boot animation appears within ~1 min and does
not indicate adbd reachability.

## Status of `--snapshot-before-shutdown`

`--snapshot-before-shutdown` is implemented and unit-tested, and its
first full classification-run use is now **done**: it captured
`bliss16-downloaded-tcg-max-smp4-8192` at the end of the 2026-12-11
Bliss 16/TCG classification run (7.58 GiB on `bliss16-data.qcow2`, host
19:12:58, VM_CLOCK 01:23:22). Snapshots now on `bliss16-data.qcow2`:
`bliss16-tcg-max-smp4-8192` (boot, 5.81 GiB),
`bliss16-download-tcg-max-smp4-8192` (download 77%, 7.58 GiB, saved
host 18:18:47), `bliss16-title-tcg-max-smp4-8192` (7.6 GiB, host
18:50:09, VM_CLOCK 01:03:30), `bliss16-login-tcg-max-smp4-8192`
(7.58 GiB, host 19:11:28, VM_CLOCK 01:22:20), and the `downloaded`
tag above. The login snapshot is restore-verified: `boot-android
--loadvm bliss16-login-tcg-max-smp4-8192`
waited 27 s and its screendump matched the capture-time TIPS LOADING
frame. `--skip-install` was likewise first fully exercised in that
run: `fgo-test --skip-install` restored the 77.4% download checkpoint
and the download resumed to completion (restored connections
recovered, per-file retry). (The unit test
`args_include_loadvm_when_configured` in `supervisor.rs` pins that the
hook emits no QEMU argument, unlike `--loadvm`.)

**Host-side file-copy checkpoint (2026-12-11, Bliss 15 WHPX).** A
`post-download-r4c` checkpoint
(`images/checkpoints/bliss-data-post-download-r4c.qcow2`,
5,438,046,208 B, sha256 `2BF63487…B9C` matching the source disk,
`qemu-img check` clean) was created by host-side file copy while the
VM was off, because `savevm` is migration-blocked on the WHPX path
(see troubleshooting). This is a disk-file checkpoint, not an
internal snapshot: it carries no VM state, is restored by copying
the file back over the live data disk (not via `-loadvm`), and holds
only while the server asset version is current (**restore verdict
TODO** — not yet exercised).

Since 2026-12-12 the convention is wrapped by `zero-sail checkpoint
save|list|restore` (`src/launcher.rs`): `save` copies the profile
data disk with sha256 (source hashed before AND after the copy) +
`qemu-img check` verification and writes the `.sha256`/`.txt`
records; `list` tabulates the checkpoints with sha256
re-verification; `restore` re-verifies sha256, keeps a `.bak` of the
current disk, copies back, and re-checks. The save→list→restore
file round-trip was exercised 2026-12-12 on a small synthetic qcow2
(unit test + CLI in a scratch cwd); the in-guest verdict for a real
Bliss restore is still the TODO above.
