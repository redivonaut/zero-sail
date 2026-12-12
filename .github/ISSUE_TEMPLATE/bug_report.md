---
name: Bug report
about: A run failed, crashed, stalled, or produced surprising output
title: ""
labels: bug
assignees: ""
---

## Host summary

<!-- OS and version, CPU model, RAM. E.g. paste `cargo run -- probe` output. -->

## QEMU version

<!-- Paste the full output of: cargo run -- check-qemu -->

## adb version

<!-- Paste the output of: adb --version -->

## Guest profile

<!-- e.g. default (Android-x86 9.0-r2), bliss (BlissOS 15.9.2), bliss16 (BlissOS 16.9.7). See docs/compatibility.md -->

## Run configuration

- Accel / CPU (`--accel` / `--cpu`):
- Memory (`--memory`):
- SMP (`--smp`):
- Snapshot flags, if any (`--loadvm` / `--snapshot-*` / `--skip-install`):

## Command line

<!-- The exact command you ran, e.g. cargo run -- fgo-test --guest bliss16 --accel tcg --cpu max --rounds 30 -->

## Expected vs actual

**Expected:**

**Actual:**

## Screendump / logcat excerpts

<!--
Paste only the relevant excerpt — the matching screendump frame name
(e.g. images/fgo-test/fgo-late-*.png) and the logcat lines around the
failure.

WARNING: redact account/session tokens, passwords, and anything
private before pasting. `fgo-logcat.txt` lives at
images/fgo-test/fgo-logcat.txt — do not paste the whole file if it
contains account material. Never attach APKs, ISOs, or disk images.
-->

## Rank reached

<!--
Use Rank terminology (not Tier): S = Android boots, A = FGO launches,
C = asset download progresses, B = title renders, D = login reached.
Modifiers: + fully completed, − entered but not achieved.
See README "Rank scale" and the Phase 4 results table for current status.
-->

## Anything else

<!-- Timing (TCG boot/download), screendump frame names, smaps/PC/strace
capture filenames under images/fgo-test/ that support the report. -->
