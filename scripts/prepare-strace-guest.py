#!/usr/bin/env python3
"""Fetch the in-guest diagnostic tools used by `fgo-test` stall analysis.

Downloads Alpine x86_64 packages (musl binaries + shared libs) into
images/strace-guest/ (gitignored):
  * strace (+ musl loader/libc, elfutils libdw/libelf/libasm, zlib, xz,
    libbz2, libzstd, musl-fts) — network/syscall tracing of the game
  * eu-stack (+ libstdc++/libgcc_s) — userspace stack samples (note: its
    per-tid PTRACE_ATTACH is denied in the guest shell domain; pcdump is
    the working sampler, see tools/pcdump)

pcdump itself is built from tools/pcdump (static musl Rust binary):
    rustup target add x86_64-unknown-linux-musl
    cd tools/pcdump && cargo build --release --target x86_64-unknown-linux-musl
    cp target/x86_64-unknown-linux-musl/release/pcdump ../../images/strace-guest/

Reuses the APK helpers from prepare-linux-smoke.py. Cache in images/cache/.
"""

import importlib.util
from pathlib import Path, PurePosixPath

spec = importlib.util.spec_from_file_location(
    "prep", Path(__file__).resolve().parent / "prepare-linux-smoke.py"
)
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)

# (package, [member prefixes]) — libs live under usr/lib in Alpine apks,
# binaries under usr/bin / sbin; symlinks are resolved in-package.
PLAN = [
    ("strace", ["usr/bin/strace"]),
    ("elfutils", ["usr/bin/eu-stack"]),
    ("musl", ["lib/ld-musl", "lib/libc.musl"]),
    ("libdw", ["usr/lib/libdw.so.1"]),
    ("libelf", ["usr/lib/libelf.so.1"]),
    ("libasm", ["usr/lib/libasm.so.1"]),
    ("libstdc++", ["usr/lib/libstdc++.so.6"]),
    ("libgcc", ["usr/lib/libgcc_s.so.1"]),
    ("musl-fts", ["usr/lib/libfts.so.0"]),
    ("zlib", ["usr/lib/libz.so.1"]),
    ("xz-libs", ["usr/lib/liblzma.so.5"]),
    ("libbz2", ["usr/lib/libbz2.so.1"]),
    ("zstd-libs", ["usr/lib/libzstd.so.1"]),
]


def main() -> int:
    cache = Path(__file__).resolve().parent.parent / "images" / "cache"
    outdir = Path(__file__).resolve().parent.parent / "images" / "strace-guest"
    cache.mkdir(parents=True, exist_ok=True)
    outdir.mkdir(parents=True, exist_ok=True)
    collected = {}
    for pkg, prefixes in PLAN:
        apk = m.fetch_apk(pkg, cache)
        members = {}
        for name, _mode, payload, sym in m.apk_members(apk.read_bytes()):
            members[name] = (payload, sym)
        for name, (payload, sym) in members.items():
            if not any(name.startswith(px) for px in prefixes):
                continue
            base = PurePosixPath(name).name
            if sym:
                target = PurePosixPath(name).parent / payload.decode()
                if str(target) in members:
                    collected[base] = members[str(target)][0]
                    print(f"{pkg}: {name} -> resolved {target}")
                else:
                    print(f"WARNING: {pkg}: unresolved symlink {name} -> {payload}")
            else:
                collected[base] = payload
                print(f"{pkg}: {name} ({len(payload)} bytes)")
    for base, data in sorted(collected.items()):
        (outdir / base).write_bytes(data)
    print(f"wrote {len(collected)} files to {outdir}: {sorted(collected)}")
    print("also build pcdump from tools/pcdump (see docstring) into the same dir")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
