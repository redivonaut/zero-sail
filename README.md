# Zero Sail (zero-sail) — research prototype

A Rust supervisor/launcher exploring how far the Fate/Grand Order (FGO)
Android APK gets under a general-purpose emulator on PC — and exactly
where/why it blocks. Windows-first (QEMU `whpx` accelerator — Windows
Hypervisor Platform), portable to Linux (`kvm`) and macOS (`hvf`) later.
Not a finished product; see the rank scale below.

## TL;DR

- **What it is:** a Rust launcher/supervisor that runs Android guests in
  QEMU and records, precisely, how far the FGO APK gets — and where/why it
  stops. A research prototype, not a product.
- **Headline result:** Android boots to **Rank S** on all guests tried, and
  FGO **launches (Rank A)**. On Bliss 15 (ARM32) the 1.37 GB download
  completes — **Rank C+** — then the game crashes loading the title screen
  (Rank B− attempted: title loading reached, title never rendered).
- **Classification update (2026-12-11):** on Bliss 16 (x86_64
  guest, arm64-v8a bundle via `libndk_translation`) under TCG
  (software emulation, slow), FGO reached **Rank B** (title rendered,
  touch verified) and **Rank D** (login reached on a fresh install:
  `TopLogin` completed, tutorial flow entered through to
  `BattleScene` setup). Bliss 15 ARM32 remains at Rank C+ with
  Rank B− attempted (title loading reached, title never rendered).
  On Bliss 15 arm64 WHPX (enriched default `-cpu`; 2026-12-11 r4)
  FGO passed Rank B/D to **Rank EX** — login completed, Terminal
  intro story skipped, tutorial battle entered and combat
  resolved. (Rank EX on the Bliss 16/TCG path above was not
  claimed.) See [Phase 4 results](#phase-4-results-so-far).
- **How to try it:** see [Usage](#usage) below. You supply your own FGO
  splits and Android images — nothing proprietary is bundled or downloaded.

### Quick glossary

- **WHPX** — Windows Hypervisor Platform, QEMU's hardware accelerator on
  Windows (fast; uses real CPU virtualization).
- **TCG** — QEMU's software CPU emulation (Tiny Code Generator): works
  without hardware virtualization, but much slower.
- **VA** — virtual address space, the memory a process can address;
  32-bit processes cap at 4 GiB (central to the Bliss 15 crash below).
- **Houdini / `ndk_translation`** — ARM-to-x86 translation layers inside
  some Android guests that let ARM apps run (Houdini on Android-x86 and
  Bliss 15; `ndk_translation` on Bliss 16).
- **smaps / RSS** — `/proc/<pid>/smaps` reports a process's memory
  mappings; RSS (resident set size) is the RAM actually held for it.

## Status

- [x] **Phase 0 — hardware probe** (`src/probe.rs`): OS/arch, virtualization detection, memory/disks, recommended QEMU accelerator.
- [x] **Phase 1 — QEMU supervisor** (`src/supervisor.rs`): locate `qemu-system-x86_64`, build launch args, dry-run `plan`, and `smoke` (QMP check, clean quit).
- [x] **Phase 2a — tiny Linux boot** (`boot-linux`; `scripts/prepare-linux-smoke.py`): PASS = sentinel marker in serial log.
- [x] **Phase 2b — Android boot** (`boot-android`; `scripts/prepare-android.py`): Android-x86 9.0-r2 reaches `sys.boot_completed=1` over adb — **Rank S**.
      Key findings: `-cpu` must stay `qemu64` (`host`/`max` trip WHPX XSAVE bug); NIC/policy-routing workaround: serial-console socket + static 10.0.2.15 + adbd on TCP 5555.
- [x] **Phase 3 — display + input**: SDL `--window` plus headless QMP screendumps/adb `input`; headless GL devices use `-display egl-headless,gl=on` automatically (`97cc990`), with an automatic loopback VNC/RFB screendump fallback when QMP returns `no surface` (`5269df8`, `--vnc-port`, automatic QMP port +1) — interactive VNC display remains not implemented.
      **Windowed input (2026-12-12):** the classic `-display sdl` click-to-grab shape with the default relative PS/2 mouse — the first click in the window grabs the pointer, Ctrl+Alt+G releases, and Android classifies the mouse as a mouse, so clicks are taps (live-verified on Bliss 15: `BTN_MOUSE` in the guest + UI reaction). Both seamless-cursor variants are broken in QEMU 11.1/11.2 Windows builds and were removed: the `usb-tablet` soft-grab drops button events for absolute devices (SDL #5301 family), and `show-cursor=on` + click-to-grab kills button delivery too — `--no-grab` is now a deprecated no-op. An **experimental `--usb-tablet` flag** (windowed only, default off) re-adds a tablet as `-device qemu-xhci -device usb-tablet` so guest clicks arrive as real TouchEvents — Bliss maps the tablet to `touch.deviceType = touchScreen` via its shipped `.idc`, which FGO's battle UI requires (it ignores mouse-source input; live-proven 2026-12-12: a delivered `BTN_MOUSE` click on a dialog button did nothing while an adb touch tap at the same coordinates worked). Caveats from live testing on QEMU 11.1.0 Windows: the seamless-cursor-era tablet diagnostics dropped button events (the upstream `grab-on-tablet` fix is not in 11.1.0), the tablet shape booted slowly (~11 min vs ~5), and QEMU crashed in the drive phase — the flag exists to test the classic `-display sdl` + tablet combination, not as a proven fix. `scripts/input-probe.ps1` synthesizes clicks/drags/keys at the window with pixel-diff verification; see [troubleshooting](docs/troubleshooting.md).
- Supervisor hardening (2026-12-11): phase-aware early-exit when the game main pid disappears after first foreground (`001b395`), and a host RAM guardrail — warn-only by default (guest + 4 GiB margin), `--ram-guard-gb N` refuses spawn below guest + N GiB (`4835b42`). (2026-12-12: commit-aware on Windows — the verdict runs on commit headroom via `GlobalMemoryStatusEx`, the ceiling `cannot set up guest memory 'pc.ram'` actually hits; physical-RAM pressure alone is a pagefile-backed paging NOTE, so a large pagefile — e.g. the reference host's 32 GiB `E:\pagefile.sys` — lets guests spawn beside RAM-heavy host processes.)
- [x] **Phase 2c — persistent `/data`** (`DATA=/dev/sda1`): one-shot Alpine formatter guest creates MBR + ext4 on first use;
      later boots reuse the disk untouched, so apps/settings/downloads persist.
- [ ] **Phase 4 — FGO investigation** (`fgo-test`): install the user-supplied
      FGO splits, launch, classify from screendumps + logcat.
      **Result so far: Rank A solid wherever the bundle launches; Rank C+
      (1.37 GB download completes) on Bliss 15 ARM32 (Rank B− attempted:
      title loading reached, title never rendered); on Bliss 15 arm64
      WHPX (enriched default `-cpu`), Rank EX (2026-12-11 r4: login
      completed, tutorial battle entered, combat resolved); on Bliss 16
      under TCG, Rank B (title rendered, touch verified) and Rank D (login
      reached on a fresh install, 2026-12-11).** Details and evidence:
      [Phase 4 results](#phase-4-results-so-far) below.
- [ ] **Phase 5 — packaging / first-run UX** (first-run UX done,
      release packaging planned): the console first-run wizard
      (`zero-sail setup`: prereq checks, guest-prep offer, splits
      check, next-command) and the disk-file checkpoint commands
      (`zero-sail checkpoint save/list/restore`) are implemented in
      `src/launcher.rs`; the release `zero-sail.exe` packaging
      (icon, portable zip vs installer, signing) is still planned /
      undecided. See [Packaging](#packaging).

## Phase 4 results so far

FGO v2.141.1, from user-supplied splits in `images/fgo/` (never committed).
Normal flow: Type-Moon logo → fiction disclaimer → CONNECTING → data-update
dialog (1.37 GB) → title → login/tutorial.

| Guest | Bundle | Accelerator | Furthest reached | First blocker |
|---|---|---|---|---|
| Android-x86 9.0-r2 | armeabi-v7a | WHPX | Disclaimer (Rank A) | Post-disclaimer stall, see below |
| Bliss 15.9.2 (Android 12) | armeabi-v7a | WHPX | Download complete (Rank C+) | Title-load crash: 32-bit VA exhaustion |
| Bliss 15.9.2 | arm64-v8a | WHPX, enriched default `-cpu` (see Bliss 15 below) | Battle entered + combat resolved (Rank EX, 2026-12-11 r4; attack-animation 8.83 FPS period-avg r5, 2026-12-11 evening) | Bare `qemu64` dies instantly (`0xdead0000`); VirGL arm64 r1 never launched (optimization.md P4) |
| Bliss 16.9.7 (Android 13) | arm64-v8a | WHPX | Installs only | `ndk_translation` F16C check; SIGILL if VEX exposed |
| Bliss 16.9.7 | arm64-v8a | TCG, `-cpu max` | Login reached — tutorial flow to `BattleScene` setup (Rank B title rendered + Rank D login) | TCG load times (~15 min title LOADING); WHPX arm64 blocked upstream |

**Rank D achieved on Bliss 16/TCG (2026-12-11, fresh install).** The
guest-log evidence is `TopLoginRequest:requestCompleted` +
`NetworkManager:EndTopLogin` (guest 18:39:44), followed by the scene
chain `TerminalScene` → `FollowerScene` (18:53:09) →
`PartyOrganizationScene` (18:53:36) → `BattleScriptScene` +
`SendStartQuestToAdManager` (18:54:26) → `BattleScene` + `StartBattle`
+ `BattleSetupRequest:requestCompleted` (18:57:19). The operator tapped
story SKIP + はい confirm (host 19:10:34–19:11:24); the endpoint frame
was TIPS LOADING into battle, with no crash/tombstone lines. Rank EX
is **not** claimed: battle's first frame was not framed (setup
completed, still TIPS-loading at the endpoint). Honest caveat: the
Terminal home UI itself sat behind identical white transition frames
(late rounds 26–41), so the progression evidence is the logcat scene
chain plus the story/TIPS frames. A Play Integrity
`requestIntegrityToken` ran during the download (guest 17:48:30,
callback 17:48:36); no integrity rejection dialog was observed and
`TopLogin` still completed — no token success/failure claim beyond
that. Existing-save transfer (引継ぎ) was **not** tested: this was a
fresh install's first login.

### Blockers fixed along the way

1. **Houdini 9 (Android-x86 9 only).** Its ISO ships a 0-byte
   `/system/lib/libhoudini.so` placeholder, and `enable_nativebridge`
   only mounts `houdini9_y.sfs` from `/data/media/0/arm/`. The harness
   fetches that sfs (`scripts/prepare-android.py`, from the still-live
   `dl.android-x86.org` endpoint) and pushes it into the guest; Houdini 9
   then loads (`Found /system/lib/libhoudini.so version 3`).
2. **Audio.** With no guest sound device,
   `AudioManager.PROPERTY_OUTPUT_SAMPLE_RATE` is null, and FGO's CRIWARE
   init crashes (`Integer.parseInt(null)` → ART abort, ~7 s after launch).
   Attaching a silent-backend `intel-hda`/`hda-duplex` (the default for
   Android boots; `--audio-device` overrides) fixes it.
3. **Immersive-mode cling.** `ImmersiveModeConfirmation` (system_server)
   keeps stealing focus for the whole run. Suppression, seeded before
   launch: `settings put secure immersive_mode_confirmations confirmed`
   (literal string) plus `policy_control immersive.preconfirms=…`; if
   needed, a reactive GOT IT tap targets the glyph centre ~(617,202)
   @1024×768. BACK is a designed no-op on that window. (This guest also
   has no ARM64 bridge — `abilist64=x86_64` only — so the arm64 bundle
   fails `NO_MATCHING_ABIS` there, as expected.)

### Android-x86 9 — post-disclaimer stall

Disclaimer → black screen at ~90 s, persisting ≥12 min. Taps reach the
game, but it never advances. Evidence (Houdini 9):

- All-thread strace (103 threads, 30 s), `/proc` snapshots, and the
  SEIZE-based PC/stack sampler in `tools/pcdump`.
- UnityMain is phasic, not continuously spinning: early samples spin in Houdini's
  translation cache (`libtcb`; stack into libunity/IL2CPP), later futex-parked with
  modest utime growth across drive+late; Loading/CRI workers sit futex-parked.
- 30 s network-filtered strace (`-e trace=network`): **zero game** network syscalls —
  UnityChoreographer `recvfrom`s the vsync pipe every ~16.6 ms throughout (vsync
  plumbing alive). DNS/connect/TLS to `game.fate-go.jp`/`data.fate-go.jp` works from
  the guest shell; the game's own sockets connect, then are abandoned.
- File reads (separate evidence, not that trace): `/proc/<pid>/io` `read_bytes`
  unchanged between stall snapshots (56,090,624 both); `files/data` is empty.
- Retest 2026-12-11 with enriched SSE
  (`qemu64,+ssse3,+sse4.1,+sse4.2,+popcnt,+aes,+pclmulqdq,+x2apic`, WHPX):
  identical stall — disclaimer frames, then pure-black drive/late frames,
  VmSize stable ~2.29 GiB, no tombstone. SSE-only CPUID gating ruled out;
  the `+AVX` variant remains queued.
- **Transplant 2 (Houdini 12 canonical patched sfs on Android-x86 9) —
  mount OK, bridge ABI version-tag failure.** The squashfs mounts
  successfully (loop4 on `/system/lib/arm`; `/system/lib/libhoudini.so`,
  5,832,600 B, bind-mounted), but `libnb` `dlopen` fast-fails:
  `cannot locate symbol "android_set_application_target_sdk_version"`
  referenced by libhoudini → `Native bridge is enabled but callbacks
  not found`; `init.svc.nativebridge=stopped`. Root cause (ELF audit):
  all 13 UND symbols exist in A9 libdl by name, but three are
  version-tagged `LIBDL_ANDROID`/`LIBC_N` in Houdini 12 vs
  `LIBC_PLATFORM` in A9 — bionic requires an exact versym match. A
  `patched+versym` variant (3-byte `.gnu.version` rewrite) is built
  and live-tested 2026-12-11: **bridge now initializes** (`Found
  version 6`, `Initialize library 12.0.0a_y... successfully`) and FGO
  starts (Java/Firebase init), but the process SIGSEGVs through a null
  pointer (`eip=0`, SEGV_MAPERR) ~230 ms later at first ARM native
  load — deterministic on every spawn. The versym+extras variant
  (`tcbxa/tcbxs/xstdata` seeded from Houdini 9) crashed **identically**
  — tcbx seeding ruled out. Later variants (2026-12-11 evening) also
  crashed identically (`eip=0`): patching all six unchecked
  `dlsym("__loader_shared_globals")` + `call eax` sites (P1-all)
  changed nothing, a shim `libx.so` supplying the symbol changed
  nothing, and direct-loading Houdini 12 in place of A9 `libnb` (ART
  accepted the v6 table; no clean reject) changed nothing. The
  globals theory is ruled out as the executing null call, and libnb
  mediation is exonerated for this crash. **Root cause found
  2026-12-11 (analyst trace):** Houdini 12's ZipArchive init
  clusters resolve six A12-mangled symbols from
  `libziparchive.so` into globals `0x6fff88…0x6fff9c` and set the
  ready flag `0x6fffa0` if *any one* resolves; on Android-x86 9
  only `_Z12EndIterationPv` exists under its A12 name, so ready=1
  with `OpenArchiveFd` NULL — the first apk zip open calls through
  null (sites `0x2b7386` / `0x2b6c38` / `0x2b6fca`). Zip extraction
  precedes guest ELF mapping/registration, which is why the
  P1-all, shim, and direct-load negatives all crashed identically:
  zip dies first. **Fix1 live-tested 2026-12-11 21:38 — crash
  CHANGED, zip fix proven:** `eip=0` is gone; the process now dies
  ~400 ms after `Initialize … successfully` with SIGSEGV
  SEGV_ACCERR, fault `0xdead0000`, pc `0x26671a` in
  `/system/lib/libhoudini.so` — Houdini's `die()` poison write at
  `0x2666b0`, i.e. an upstream checked failure on the main thread,
  reached only after zip extraction passed. Next is the
  identified-caller patch (fix2 lane): the `die()`→`ret`
  diagnostic (`fix2diag`) and the globals-combo variant are
  built, **NOT live-tested** (see troubleshooting).
- Conclusion: a local wait, most consistent with an async-load completion
  signal (futex/atomic) lost under Houdini 9 vs Unity 6000.0.68f1 — a
  translator incompatibility, not a network problem. (Play Asset Delivery
  ruled unlikely: no asset-pack splits in the XAPK, no PlayCore classes.)

### Bliss 15 — download completes, title load crashes (ARM32)

Here Houdini ships in-system, and the stall above disappears:
disclaimer → data-update prompt → **1.37 GB download completes
(Rank C+)** → then a deterministic crash while loading the title screen
on the graphics thread. (Rank B− attempted: title loading was reached,
but the title never rendered.)

- `malloc(16777240) failed` → `std::bad_alloc` (one title-load
  signature; the fallback signature was previously recorded as a null
  deref in `libhoudini.so`), independent of guest RAM (6/8/10 GiB).
- An adb-root `/proc` capture at the crash window confirms **32-bit VA
  exhaustion**: VmSize 3.65 GiB of the 4 GiB VA space; RSS 2.0 GiB
  (2.2 GiB was already mapped at the Android-x86 stall point).
- **`--smp 2` VA experiment (2026-12-11) — FAILED / ruled out.** Run
  `images/fgo-test-R4a-smp2/` (QEMU spawn 20:29:31; smp2/qemu64/8192/q35/whpx,
  rounds 4) progressed disclaimer → CONNECTING → SERVANT LOADING tip,
  then died 20:32:13: SIGSEGV (SEGV_ACCERR, fault addr 0x35e0838) in
  `/system/vendor/lib/libhoudini.so` on UnityGfxDeviceW, with
  malloc/`std::bad_alloc` count = 0 this run — an alternate baseline
  signature at the same wall (see troubleshooting). Title never
  rendered; supervisor **NOT LAUNCHED**. VmSize: 45 s 3,319,720 kB →
  drive1 3,521,592 kB → drive2 3,870,232 kB (3.691 GiB ≈ baseline
  3.65 GiB, Δ≈0); Threads 116 → 107 → 106. Conclusion: smp does not
  move VA; `--smp 2` ruled out. Title-load death is now observed with
  two signatures (bad_alloc **and** libhoudini SEGV_ACCERR) at the
  same wall.
- **Low-RAM cmdline experiment (2026-12-11, R4c) — FAILED / ruled out.**
  `androidboot.debug.force_low_ram=true` + `androidboot.ro.config.low_ram=true`
  reach the guest only as `ro.boot.*` props (init mapping), which no
  A12 reader consults (`ro.config.low_ram` stayed build.prop `false`;
  AMS/ART read the unprefixed props once at zygote preload). Run
  (`images/fgo-test-R4c-lowram2/`) downloaded the current 1.37 GB set
  (server asset version had rolled to a new directory) then died at
  title load 21:02:21: SIGSEGV in Job.Worker 1 (tid 3883, fault
  addr 0x1800), immediately after a UnityGfxDeviceW crash dump
  (SIGTRAP) — zero `malloc(`/`bad_alloc` lines in the R4c logcat,
  unlike R5. VmSize late3 3,993,708 kB (3.81 GiB). VA wall
  unchanged.
- **Low-RAM initrd experiment (2026-12-11, R5) — FAILED / ruled out.**
  Outer-initrd bind-mount injection of `ro.config.low_ram=true` (copies
  of the system/product build.props, Bliss's own device.prop idiom):
  the prop landed live (`getprop ro.config.low_ram` → `true`) — unlike
  R4c's dead cmdline channel — yet FGO died at title load 21:23:49 with
  the identical signature (`malloc(16777240) failed` → `std::bad_alloc`,
  UnityGfxDeviceW SIGABRT; VmSize 45 s 3,978,444 kB, Threads 122). Low-RAM
  mode does not move the title-load VA wall; the patched-ISO route to
  the same prop is now redundant. Stock initrd restored after the run.
- **Post-download R4c checkpoint (2026-12-11).** A `post-download-r4c`
  qcow2 checkpoint (`images/checkpoints/bliss-data-post-download-r4c.qcow2`,
  5,438,046,208 B, sha256-verified, `qemu-img check` clean) was created
  by host-side file copy while the VM was off, since `savevm` is blocked
  on the WHPX path — a disk-file checkpoint, not an internal snapshot.
  No restore verdict recorded yet (**TODO**).
- **Screen-quality launch-arg experiment (2026-12-11, R6) —
  uninterpretable as a VA test.** Run
  (`images/fgo-test-R6-screenquality/`) passed
  `-screen-quality Very Low -job-worker-count 2` via the
  supervisor's `am start -e unity` hook — the hook itself is
  live-verified (launch Intent carries extras; activity Fully
  drawn +12s928ms). Died 21:26:16: SIGSEGV in Job.Worker 0 (fault
  addr `0x1c8e4`) with a UnityGfxDeviceW null-deref dump;
  `malloc(`/`bad_alloc` count = 0; VmSize at 45 s 3,572,580 kB,
  Threads 124; TitleScene never reached (count 0). Research
  verdict: `-screen-quality` is documented standalone-only on
  Android, and `Very Low` is two space-split tokens, so it likely
  never engaged; `-job-worker-count` is valid on Android. R6
  therefore tests neither lever cleanly. Correct next runs
  (**TODO**): canary `-job-worker-count 0` with a thread census,
  then R7 `-systemallocator`.
- **Unity job-worker canary (2026-12-11) — arg proven,
  insufficient alone.** `-job-worker-count 0` parsed live (logcat
  `Creating JobQueue using job-worker-count value 0`); download-phase
  VA stayed flat (scudo pinned at 315,208 kB; VmSize 3,722,740 kB
  at 91.0% downloading, 134,888 kB free below 2 GiB), and the
  post-download burst then arrived at about half the R4c rate
  (+182,968 kB in 55 s) without shrinking — at the last capture
  free below 2 GiB was 15,948 kB, largest hole 2,256 kB, and the
  16,388 kB block count already at the fatal value 14: already in
  the fatal envelope (~75% would die before a stable title).
  Workers 0 serialises the burst; it does not create headroom.
  Next run R7 (**TODO**), exact config `-systemallocator
  -job-worker-count 0`, keeping workers 0 constant.

The arm64 bundle on this guest: the bridge is **present host-side
and, with the right CPU string, live** (Bliss 15 inventory:
`/vendor/lib64/libhoudini.so` is a real ELF64 x86-64 file,
7,416,792 B; `abilist64` advertises `arm64-v8a`). **R1 (bare
`qemu64`):** installs, then dies instantly — SIGSEGV `0xdead0000`
in UnityMain ~2 s after Houdini 12.0.0a_z initializes; the
translator gate there needs SSE4.2-family features bare `qemu64`
lacks (opcode 920). Bare `qemu64` is the harness default and
will always die there. **R2 (enriched CPU) LIVE WORKS:**
`--cpu "qemu64,+ssse3,+sse4.1,+sse4.2,+popcnt,+aes,+pclmulqdq"`
(exact string — load-bearing, do not trim) installs `arm64-v8a`,
boots to the download phase (SERVANT tip; `du` 1345 MB), and
**reached the title screen 2026-12-11 21:57 — Rank B on the
Bliss 15 arm64 WHPX path**; ToS accepted. At title, SurfaceFlinger
`--latency` on the BLAST layer gave a median present interval of
32.4 ms (~30.9 fps; last 40 frames 31.7 ms) — the Unity 30 cap
region — and the thread census was unsaturated: UnityMain
0.38 core, UnityGfxDeviceW ~0.9 core, 1.38 cores total of 4.
A windowed user-drive session the same evening recorded Rank A
(`fgo-test` OK) with the download of the rolled asset set in
progress (66.9% at close). **R4 (2026-12-11) — Rank EX on this
path:** the download of the current 1.37 GB asset set completed
inside the `--hold-open` park of
`fgo-test --guest bliss --apk-dir images/fgo/arm64_v8a --no-reinstall --no-drive-taps --hold-open`
(no explicit `--cpu` — the enriched `bliss` profile default,
validated live). Title was reached (`TitleScene` 22:26:37). On
the clean title segment (untapped dwell, SF `--latency` BLAST
layer, tail-40, 127/127 valid) the median present interval was
32.711 ms = **30.57 FPS** (period identical); census total
1.454 cores, UnityMain 0.415. Tap-through then completed login
(`TopLoginRequest:requestCompleted` 22:27:32), skipped the
Terminal intro story, and reached `BattleScene` (22:28:18) →
TIPS LOADING → battle first frame (tutorial mock battle,
Berserker 100,000 HP) at ~22:29–22:30. **Battle dwell FPS:
median 30.57 FPS col2 / 28.65 col3, period ~28.4 FPS; census
2.711 cores, UnityMain 0.729.** Combat executes: Attack →
3-card select → 3rd Attack Arts animation; enemy HP
100,000 → 92,713; Saber NP 0% → 5% — battle entered and combat
resolved (**Rank EX**, beyond Rank D). Post-download checkpoint
saved: `images/checkpoints/bliss-data-post-download-arm64-r4.qcow2`
(sha256 `09FBD886...7927` MATCH, as recorded).
**Evening attack-animation check (2026-12-11, r5/r6):** SF
`--latency` BLAST tail-40, window proven by pre/post screencaps
(card-burst → 3rd Attack Arts; enemy HP delta) — r5 period-avg
**8.83 FPS (113.2 ms)**, tail-median 13.10 FPS (76.3 ms),
full-window median 18.3 FPS; r6 same-session baseline anim@800
period 7.34 FPS (136.2 ms) / median 11.46 FPS (87.2 ms). Zero
frames ≤20 ms in the animation window (never exceeds the cap
during combat); dwell stays 30.57 FPS. Raster/CPU-bound during
effects, not vsync-cap-bound. **VirGL arm64 r1 (2026-12-11
evening; `GRALLOC=minigbm`, `HWC=drm_minigbm`, `video=1280x720`)
— NEVER-LAUNCHED:** Unity hardware-warning → "Unable to
initialize the Unity Engine Graphics API"; 52× `SET_SCANOUT`
(ctrl `0x103` / error `0x1203`; same root-cause family as the
ARM32 hang, error-exit manifestation); supervisor VNC+QMP
screendumps all failed (0 frames; driver adb screencaps worked);
QEMU exited `0xc0000005` (access violation) at end. Falsifies the simple
"drop `_arcvm`" fix (see [optimization.md P4](docs/optimization.md)).
Next candidate V2 `HWC=drmfb` is prepped temp-only, not run.

### Bliss 16 — x86_64 guest; arm64 bundle needs TCG on this host

Bliss 16 is an x86_64 BlissOS guest (Android 13); the arm64-v8a
bundle runs through `libndk_translation` 0.2.3 (not Houdini).
Under WHPX the arm64 bundle aborts in a Unity job worker:
`CHECK failed: HostPlatform::kHasF16C`. Exposing
`+f16c/+sse4.2/+avx/+xsave` via `-cpu` only changes the failure to
SIGILL at the translator-emitted VEX F16C convert
(`ConvertF16F32+15`) itself — VEX execution is broken under WHPX
on this host. The post-fix Weil binary already contains the
XSAVE fixes `b63d6420` + `3e985595` and still SIGILLs identically:
Bliss 16/WHPX is closed until an upstream `#4196`-class fix
lands.

Under **TCG** (`--accel tcg --cpu max`) the same bundle runs cleanly:
disclaimer → CONNECTING → cache-clear/data-update dialogs, with no
crashes. It is a 64-bit process at VmSize ~37 GiB, so there is no VA
wall; the only problem is speed (software emulation of an
already-translated workload). Classification therefore needs long runs
(`--rounds` in the dozens; late-phase taps alternate centre / data-update
START button so late dialogs still get tapped).

**Outcome (2026-12-11 classification run completed).** The run was
restored from the 77.4% download checkpoint (tag
`bliss16-download-tcg-max-smp4-8192`, saved 18:18:47) via
`fgo-test --skip-install` — the first full exercise of `--skip-install`
**and** of `--snapshot-before-shutdown`. The download resumed in the
restored session: 77.4% → 82.9% (host 18:28:36) → 90.2% (18:31:28) →
97.7% (18:34:36) → complete by 18:35:33, with the restored connections
recovering (per-file retry). The title LOADING screen (black +
intermittent diamond spinner) took ~15 min; the title screen rendered
at host 18:50:04 (guest log `TitleScene` 18:37:11; the guest clock lags
the host by ~13–14 min), and touch input was verified (a tap advanced
title → ToS dialog, and the agree tap worked). Title-load RSS grew
from 1.62 GiB at LOADING start to ~2.65 GiB; VmSize was ~38 GiB (no VA
wall). Login then completed as recorded above — `TopLogin` at guest
18:39:44, the scene chain through to `BattleScene` setup at guest
18:57:19, story SKIP + はい confirm tapped by the operator (host
19:10:34–19:11:24), ending on a TIPS LOADING frame with no
crash/tombstone lines: **Rank B achieved** (title rendered + touch)
and **Rank D achieved** (login reached). Rank EX was not
assessed/claimed — battle's first frame was not framed, the endpoint
still being TIPS-loading — and the Terminal home UI itself was behind
identical white transition frames (late rounds 26–41), so progression
rests on the logcat scene chain + story/TIPS frames. Snapshots now on
`bliss16-data.qcow2`: `bliss16-tcg-max-smp4-8192` (boot, 5.81 GiB),
`bliss16-download-tcg-max-smp4-8192` (download 77%, 7.58 GiB),
`bliss16-title-tcg-max-smp4-8192` (7.6 GiB, host 18:50:09, VM_CLOCK
01:03:30), `bliss16-login-tcg-max-smp4-8192` (7.58 GiB, host 19:11:28,
VM_CLOCK 01:22:20), and `bliss16-downloaded-tcg-max-smp4-8192`
(7.58 GiB, host 19:12:58, VM_CLOCK 01:23:22 — the
`--snapshot-before-shutdown` capture, its first use). The login
snapshot is restore-verified:
`boot-android --loadvm bliss16-login-tcg-max-smp4-8192` waited 27 s and its screendump
matched the capture-time TIPS LOADING frame.

To avoid paying the cold-boot cost every run, a booted guest can be
snapshotted (`--snapshot-after-boot <tag>`; internal qcow2 `savevm`,
5.81 GiB VM state) and restored with `--loadvm <tag>`: measured restore
was `waited 26s` to `boot_completed=1`, vs ~3 min cold. Note restore
reverts the disk to the snapshot point, so post-snapshot
installs/downloads are redone — snapshots save boot time, not game
progress. `--snapshot-before-shutdown <tag>` instead checkpoints at the
end of a run (e.g. post-download) for the same kind of restore; it was
first exercised at the end of the 2026-12-11 Bliss 16 classification
run (the `downloaded` snapshot). Restoring
a mid-download checkpoint via plain `fgo-test` would still reinstall and
relaunch (killing the running game), so `fgo-test --skip-install` resumes
a restored session instead: it skips install-multiple, the Houdini
push/wait, the snapshot-after-boot capture, and the monkey launch (preserving the restored logcat to a file first), and lets the
drive/late phases shepherd the already-running app. That resume is now
proven: in the 2026-12-11 run, `--skip-install` restored the 77.4%
download checkpoint and the download resumed to completion — the
restored connections recovered (per-file retry). Keyguard
unlock now also sends a swipe-up, which snapshot-restored Bliss 16
guests need.

### Attempted and discarded

- **`HWC=drmfb GRALLOC=gbm` on Bliss 15** (candidate low-VA graphics
  profile): the guest never reaches `boot_completed` — graphics init
  wedges with no usable DRM device on QEMU std-VGA. Not viable.

### Diagnostics tooling

<details>
<summary>Tooling notes (click to expand)</summary>

- `scripts/prepare-strace-guest.py` — Alpine strace/eu-stack + libs into
  `images/strace-guest/` (gitignored).
- `tools/pcdump` — SEIZE-based PC/stack sampler (static musl). Needed
  because SIGQUIT dumps crash under Houdini and per-TID `eu-stack` attach
  is EPERM in the guest shell domain.
- `fgo-test` automatically runs network strace + PC sampling + root
  `/proc` snapshots (incl. smaps at 45 s / drive / late points);
  `--rounds N` shortens the late-observation phase.
- Serial-root diagnostics exist only on Android-x86 9 (Bliss has no
  console shell); the core install/launch/drive flow works on all guests.
- `scripts/input-probe.ps1` — host-side window-input probe (PowerShell
  5.1): finds the QEMU SDL window by title prefix, positions the
  cursor via `SetCursorPos` (raw screen coordinates; exact on
  multi-monitor hosts), synthesizes clicks/drags/keys, reports
  before/after pixel diffs; see the troubleshooting entry "Clicks in
  the SDL window do not reach the guest".

</details>

## Packaging

Goal: a double-clickable `zero-sail.exe` on Windows whose first run
takes a user from a clean checkout to a bootable FGO guest, without
bundling anyone else's game data. The **first-run UX half is
implemented** (2026-12-12: console wizard + checkpoint commands in
`src/launcher.rs`); the **release-packaging half** (icon, portable
zip vs installer, signing, release process) is still planned /
undecided — the decision-ready analysis lives in
[docs/packaging.md](docs/packaging.md).

Implemented first-run flow (`zero-sail setup`):

- **Prerequisite checks** — QEMU (`qemu-system-x86_64`, via the same
  `locate_qemu` the run paths use), `adb` (platform-tools, via
  `locate_adb`), and on Windows the `HypervisorPlatform` feature:
  probed read-only (a running hypervisor answers via CPUID; the
  authoritative `Get-WindowsOptionalFeature` check needs elevation,
  so the wizard prints the elevated check/enable commands instead).
  Each missing item prints its install/enable pointer (see
  [Prerequisites](#prerequisites-phase-1) below).
- **Guest image preparation** — the chosen profile's
  kernel/initrd/ISO are checked against the `guest_profile()` paths;
  when missing, the wizard prints the profile-correct prep command
  (`scripts/prepare-android.py` / `prepare-bliss.py`, plus
  `--version 16` for Bliss 16) and offers to run it via python
  (output streamed). The persistent ext4 `DATA=` qcow2 disk is
  created and formatted automatically on first boot (formatter
  guest); its absence is reported, not treated as an error.
- **Your own FGO splits** — the splits dir (default
  `images/fgo/arm64_v8a`) is verified for the base APK + the
  ABI-matching config split; `.xapk` extraction is explained when
  missing. Splits are never bundled or downloaded by Zero Sail.
- **Exact next command** — the wizard ends by printing the
  `fgo-test` command line for the resolved profile (`--window`,
  `--memory`; `--no-reinstall` when the persistent disk already
  exists; `--accel tcg --cpu max` for Bliss 16).
- **Checkpoint / restore** — `zero-sail checkpoint save|list|restore`
  wraps the disk-file checkpoint convention
  (`images/checkpoints/<name>.qcow2` + sha256 + metadata record;
  `savevm` is migration-blocked on the WHPX path, so checkpoints are
  disk files, not internal snapshots): `save` copies the profile
  data disk with sha256 + `qemu-img check` verification, `list`
  tabulates and re-verifies, `restore` keeps a `.bak` of the current
  disk, copies back, and re-checks. A checkpoint holds only data the
  user downloaded on their own disk; it is explicitly not a shipped
  preload — redistributing FGO data is out of scope and downloaded
  assets are version-locked to the game build anyway.
- **CI-friendly** — every step works non-interactively via
  `--guest` / `--apk-dir` / `--memory` / `--yes`; prompts appear only
  on a terminal.

Still planned / undecided (release packaging):

- App icon; portable zip vs installer vs winget (analysis and
  recommendation in [docs/packaging.md](docs/packaging.md): portable
  zip first).
- Signed release process (no tagged releases exist yet).
- Automated install + in-game 1.37 GB download orchestration with a
  checkpoint taken *after* the download completes (the `checkpoint`
  commands exist; the automatic download-then-save flow is not
  wired).
- Later launches restoring the checkpoint/persistent disk as the
  fast path (cf. the existing `--snapshot-after-boot`/`--loadvm`
  restore: 26 s waited vs ~3 min cold boot on Bliss 16/TCG), with a
  cold boot as fallback if no valid checkpoint exists.

Release build: `cargo build --release` produces `zero-sail.exe`
(~5 MB). The first-run UX is a console wizard (not a GUI shell);
`zero-sail help` lists the `setup` / `checkpoint` entries.

## Usage

```bash
cargo run -- probe            # human-readable report
cargo run -- probe --json     # machine-readable report
cargo run -- check-qemu       # find QEMU + version
cargo run -- plan             # dry-run: print the QEMU command line
cargo run -- smoke            # spawn QEMU (no guest), QMP check, clean quit
cargo run -- smoke --window   # same, with an SDL window (Phase 3)
python scripts/prepare-linux-smoke.py   # fetch tiny Linux guest into images/
cargo run -- boot-linux       # boot it headless; PASS = serial-log marker seen
python scripts/prepare-android.py       # fetch Android-x86 9.0-r2 ISO + kernel/initrd
cargo run -- boot-android     # boot Android headless; PASS = adb sys.boot_completed=1 ([--window] [--no-grab])
cargo run -- fgo-test         # Phase 4: install splits from images/fgo/armeabi_v7a,
                              # launch FGO, screendumps + logcat to images/fgo-test/
                              # (--rounds N shortens late observation; default 8)
python scripts/prepare-strace-guest.py  # fetch in-guest strace tools (+ build
                              # tools/pcdump per that script's docstring)
# Bliss guests (profiles built in; prep downloads+verifies+extracts):
python scripts/prepare-bliss.py            # Bliss 15.9.2 (Houdini bridge)
python scripts/prepare-bliss.py --version 16  # Bliss 16.9.7 (ndk_translation)
cargo run -- boot-android --guest bliss
cargo run -- fgo-test --guest bliss --rounds 6 --window  # --window: interactive SDL window — first click in it grabs the pointer, Ctrl+Alt+G releases
# Experimental touch path (windowed only): --usb-tablet attaches qemu-xhci +
# usb-tablet so guest clicks arrive as TouchEvents (FGO's battle UI ignores
# mouse-source input); default off — caveats in Status/Phase 3 above.
# Bliss 16 under the default WHPX aborts (ndk_translation F16C check, see
# Phase 4 results); the known-working form is TCG, which is slow, so allow
# many rounds:
cargo run -- fgo-test --guest bliss16 --apk-dir images/fgo/arm64_v8a --accel tcg --cpu max --rounds 30
# Snapshot a booted guest, then restore it instead of cold-booting
# (measured on Bliss 16/TCG: restore waited 26s vs ~3 min cold boot;
# snapshot VM state 5.81 GiB on the data qcow2. Same accel/cpu/smp/memory
# required; restore reverts the disk, so installs/downloads are redone):
cargo run -- boot-android --guest bliss16 --accel tcg --cpu max --memory 8192 --smp 4 --timeout 900 --snapshot-after-boot bliss16-tcg-max-smp4-8192
cargo run -- boot-android --guest bliss16 --accel tcg --cpu max --memory 8192 --smp 4 --timeout 300 --loadvm bliss16-tcg-max-smp4-8192
# First-run wizard (prereqs + guest-prep offer + splits check, then the
# exact fgo-test command; --guest/--apk-dir/--memory/--yes for CI):
cargo run -- setup --guest bliss --yes
# Disk-file checkpoints under images/checkpoints/ (savevm is
# WHPX-blocked, so checkpoints are disk files, not internal snapshots):
cargo run -- checkpoint save --profile bliss --name post-download
cargo run -- checkpoint list
cargo run -- checkpoint restore --profile bliss --name post-download
cargo test                    # unit tests (accel selection, QEMU args)
```

## Documentation

- [Architecture](docs/architecture.md) — how the CLI, supervisor, QEMU/QMP/serial/adb driving, the `DATA=` disk/formatter, and run outputs fit together.
- [Guests](docs/guests.md) — built-in guest profiles, kernel append lines, ARM bridges, accel/CPU constraints, and prep scripts.
- [Snapshots](docs/snapshots.md) — `--snapshot-after-boot` / `--loadvm` / `--snapshot-before-shutdown` / `--skip-install`: mechanics, tag rules, and restore trade-offs.
- [Troubleshooting](docs/troubleshooting.md) — recorded failure signatures as symptom → cause → fix/diagnostic.
- [Development](docs/development.md) — build/test/run commands, repo layout, environment variables, `images/` policy, and code-style notes.
- [User guide](docs/user-guide.md) — clean-Windows first run: prerequisites, guest prep, first boot, your own splits, screens and timings you will see.
- [Packaging](docs/packaging.md) — Phase 5: first-run wizard + checkpoint commands (implemented, `src/launcher.rs`) and the decision-ready release-packaging analysis: portable zip vs installer vs winget, recommended zip layout, release checklist (planned).
- [Optimization](docs/optimization.md) — single-variable boot/load experiment runbook (cold-boot matrix, winner-takes-all Phase 2), measured baselines, and the boot-watcher tool.
- [Diagnostics](docs/diagnostics.md) — automatic `fgo-test` captures, manual adb captures, in-guest tool builds, frame-file naming, and QMP notes.
- [FAQ](docs/faq.md) — honest answers and known limitations (login/save status, TCG speed, downloads, audio, missing hardware).
- [Changelog](CHANGELOG.md) — milestone log grouped by theme under Unreleased; no tagged releases yet.
- [Compatibility](docs/compatibility.md) — tested QEMU/adb/guest versions, WHPX accelerator and XSAVE-caveat host context, per-guest Rank results, and explicitly untested combinations.
- [Contributing](CONTRIBUTING.md) — build/test/run commands, repo layout, `images/` policy, Rank terminology, and PR expectations.
- [Security](SECURITY.md) — local research-tool threat model (localhost QMP/serial/adb control channels) and private vulnerability reporting.

## Rank scale (what "done" means for research)

Formerly called tiers; the letters are retained.

Listed in the order the game flow reaches them (download before title,
despite the B/C lettering). Modifiers: + = milestone fully completed
(exceeds the minimum definition); − = milestone entered but not achieved
(e.g. its loading screen/dialog reached, the milestone itself not rendered).

- **S** — Android boots under this launcher
- **A** — FGO installs/launches (splash screen)
- **C** — Asset download progresses
- **B** — Title screen renders, touch input works
- **D** — Login reached (integrity/emulator checks may block here; a clean,
      documented rejection is a valid result)
- **EX** — beyond the standard scale: reserved for results past Rank D
      (e.g. sustained tutorial/gameplay). Unquantifiable/outside this
      ladder; reached on Bliss 15 arm64 WHPX (2026-12-11 r4).

## Prerequisites (Phase 1+)

- QEMU (`qemu-system-x86_64` on PATH, or set `ZERO_SAIL_QEMU` to its path)
- Android platform-tools (`adb`)
- On Windows: the `HypervisorPlatform` optional feature, checked elevated:

```powershell
Get-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform
```

## Non-goals

No bypassing Play Integrity / anti-tamper, no redistributing FGO or Android
images, no modifying the game. Use only with your own account/APK at your own
risk — emulators are unsupported by the publisher.

## License

Dual-licensed under MIT OR Apache-2.0 (`LICENSE-MIT` / `LICENSE-APACHE`;
`Cargo.toml` declares the same). This covers the Zero Sail code only:
QEMU is an external process we launch (its own GPL terms apply to it),
guest images are downloaded under their own licenses, and FGO itself is
user-supplied and not covered — see Non-goals above.
