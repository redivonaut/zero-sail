#!/usr/bin/env python3
"""Prepare the Android-x86 9.0-r2 guest used by Phase 2b (`fgo-emu boot-android`).

Downloads the official Android-x86 9.0-r2 ISO (SourceForge) into images/
and extracts `kernel` + `initrd.img` from it — the Rust supervisor boots
those directly with QEMU -kernel/-initrd (no GRUB menu, deterministic
headless boot) while the ISO stays attached as a CD-ROM so the initramfs
can find system.sfs on it, exactly like a Live CD boot.

Why Android-x86 9.0 and not Bliss: Bliss docs state Bliss 14+ does not
work on Windows QEMU (no software rendering path), while Android-x86 9
software-renders on a plain VGA device and supports legacy BIOS boot,
Live CD mode, SETUPWIZARD=0, and AUTO_INSTALL for later persistence.

Everything lands in images/ (gitignored). Re-running reuses the ISO
unless --force is given.
"""

import argparse
import hashlib
import shutil
import subprocess
import sys
import urllib.request
from pathlib import Path

ISO_URL = (
    "https://downloads.sourceforge.net/project/android-x86/"
    "Release%209.0/android-x86_64-9.0-r2.iso"
)
ISO_NAME = "android-x86_64-9.0-r2.iso"
ISO_SIZE = 965_738_496  # bytes, per SourceForge Content-Length

# Intel Houdini 9 translator squashfs for ARM32 apps on x86 (`libnb`'s payload).
# The 9.0-r2 ISO does NOT bundle it: /system/lib/libhoudini.so is a 0-byte
# placeholder and the guest `enable_nativebridge` service loops trying to
# mount houdini9_y.sfs from /data/media/0/arm/. The official endpoint still
# serves it (302 -> mirror, 42,778,624 bytes, verified 2026-12-11); the Rust
# harness pushes this file into the guest before launching ARM apps.
HOUDINI_URL = "http://dl.android-x86.org/houdini.php?v=9_y"
HOUDINI_NAME = "houdini9_y.sfs"
HOUDINI_SIZE = 42_778_624


def download(url: str, dest: Path) -> None:
    dest.parent.mkdir(parents=True, exist_ok=True)
    curl = shutil.which("curl")
    if curl:
        print(f"downloading {url}\n  -> {dest} (via curl)")
        subprocess.run([curl, "-L", "--fail", "-o", str(dest), url], check=True)
    else:
        print(f"downloading {url}\n  -> {dest} (via urllib)")
        req = urllib.request.Request(url, headers={"User-Agent": "fgo-emu-prep"})
        with urllib.request.urlopen(req, timeout=120) as resp, open(dest, "wb") as f:
            done = 0
            while True:
                chunk = resp.read(1 << 20)
                if not chunk:
                    break
                f.write(chunk)
                done += len(chunk)
                if done % (100 << 20) < (1 << 20):
                    print(f"  {done / 1e6:.0f} MB", flush=True)


def sha256_short(p: Path) -> str:
    h = hashlib.sha256()
    with open(p, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()[:16]


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--force", action="store_true", help="re-download ISO even if present")
    args = ap.parse_args()

    root = Path(__file__).resolve().parent.parent
    images = root / "images"
    images.mkdir(parents=True, exist_ok=True)
    iso = images / ISO_NAME

    if args.force and iso.exists():
        iso.unlink()
    if iso.exists() and iso.stat().st_size == ISO_SIZE:
        print(f"ISO cached: {iso} ({iso.stat().st_size} bytes)")
    else:
        if iso.exists():
            print(f"ISO size mismatch ({iso.stat().st_size} != {ISO_SIZE}); re-downloading")
            iso.unlink()
        download(ISO_URL, iso)
    if iso.stat().st_size != ISO_SIZE:
        print(f"ERROR: ISO size {iso.stat().st_size} != expected {ISO_SIZE}")
        return 1
    print(f"ISO ok: {iso} sha256:{sha256_short(iso)}...")

    out_dir = images / "android-x86"
    out_dir.mkdir(parents=True, exist_ok=True)
    tar = shutil.which("tar")
    if not tar:
        print("ERROR: `tar` not found on PATH (needed to extract the ISO; "
              "Windows ships bsdtar as tar.exe)")
        return 1
    print(f"extracting kernel + initrd.img via {tar} ...")
    subprocess.run(
        [tar, "-xf", str(iso), "-C", str(out_dir), "kernel", "initrd.img"],
        check=True,
    )
    for name in ("kernel", "initrd.img"):
        p = out_dir / name
        if not p.exists() or p.stat().st_size == 0:
            print(f"ERROR: extraction did not produce {p}")
            return 1
        print(f"  {p} ({p.stat().st_size} bytes, sha256:{sha256_short(p)})")

    houdini = images / HOUDINI_NAME
    if houdini.exists() and houdini.stat().st_size == HOUDINI_SIZE:
        print(f"Houdini cached: {houdini} ({HOUDINI_SIZE} bytes)")
    else:
        if houdini.exists():
            print(f"Houdini size mismatch ({houdini.stat().st_size} != {HOUDINI_SIZE}); re-downloading")
            houdini.unlink()
        download(HOUDINI_URL, houdini)
    if houdini.stat().st_size != HOUDINI_SIZE:
        print(f"WARNING: Houdini size {houdini.stat().st_size} != expected {HOUDINI_SIZE} (continuing; guest will tell us)")
    else:
        print(f"Houdini ok: {houdini} sha256:{sha256_short(houdini)}...")

    print("\nReady. Boot it with:  cargo run -- boot-android")
    return 0


if __name__ == "__main__":
    sys.exit(main())
