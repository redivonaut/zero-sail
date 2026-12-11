#!/usr/bin/env python3
"""Prepare the BlissOS 15.9.2 guest used as the Phase 4 A/B test vehicle.

Downloads the official BlissOS 15.9.2 Gapps ISO from SourceForge into
images/ (2,078,277,632 bytes, sha256 pinned below) and extracts `kernel` +
`initrd.img` from it — the Rust supervisor boots those directly with
QEMU -kernel/-initrd (same layout as Android-x86: kernel, initrd.img and
system.sfs at the ISO root; the in-tree initrd finds system.sfs on the
attached CD-ROM). Bliss ships its ARM translation bridge in-system
(Houdini + libnb under /system), so unlike Android-x86 9 no sideload is
needed. Use it via:

    cargo run -- fgo-test --guest bliss ...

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

# version -> (ISO url, ISO filename, size, sha256, extract subdir)
VARIANTS = {
    "15": (
        "https://sourceforge.net/projects/blissos-x86/files/Official/"
        "BlissOS15/Gapps/Generic/Bliss-v15.9.2-x86_64-OFFICIAL-gapps-20241012.iso/download",
        "bliss-v15.9.2.iso",
        2_078_277_632,
        "0d95b2d15a2c5e24b5fb21d068780ee6061213b45dd7dd8550f6bafc096ec713",
        "bliss",
    ),
    "16": (
        "https://sourceforge.net/projects/blissos-x86/files/Official/"
        "BlissOS16/Gapps/Generic/Bliss-v16.9.7-x86_64-OFFICIAL-gapps-20241011.iso/download",
        "bliss16-v16.9.7.iso",
        2_429_550_592,
        "17137711fb42236640ac6fe4421fcb3bd15710065fcf75c20807c018f42e3751",
        "bliss16",
    ),
}


def download(url: str, dest: Path) -> None:
    dest.parent.mkdir(parents=True, exist_ok=True)
    curl = shutil.which("curl")
    if curl:
        print(f"downloading {url}\n  -> {dest} (via curl)")
        subprocess.run([curl, "-L", "--fail", "-o", str(dest), url], check=True)
    else:
        print(f"downloading {url}\n  -> {dest} (via urllib)")
        req = urllib.request.Request(url, headers={"User-Agent": "zero-sail-prep"})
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


def sha256_hex(p: Path) -> str:
    h = hashlib.sha256()
    with open(p, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--force", action="store_true", help="re-download ISO even if present")
    ap.add_argument("--version", choices=["15", "16"], default="15", help="BlissOS major version")
    args = ap.parse_args()
    ISO_URL, ISO_NAME, ISO_SIZE, ISO_SHA256, OUT_SUBDIR = VARIANTS[args.version]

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
    digest = sha256_hex(iso)
    print(f"ISO ok: {iso} sha256:{digest[:16]}...")
    if digest != ISO_SHA256:
        print(f"ERROR: sha256 mismatch:\n  got      {digest}\n  expected {ISO_SHA256}")
        return 1

    out_dir = images / OUT_SUBDIR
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
        print(f"  {p} ({p.stat().st_size} bytes, sha256:{sha256_hex(p)[:16]})")

    guest = "bliss" if args.version == "15" else "bliss16"
    print(f"\nReady. Boot it with:  cargo run -- boot-android --guest {guest}")
    print(f"or for Phase 4:       cargo run -- fgo-test --guest {guest}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
