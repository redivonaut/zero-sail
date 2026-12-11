#!/usr/bin/env python3
"""Prepare the tiny Linux guest used by the Phase 2a boot test.

Downloads (stdlib only, no third-party packages):
  * Alpine `linux-virt` kernel APK (boot/vmlinuz-virt + config) — its
    config is checked for a built-in 8250 serial console + initrd support.
  * A static BusyBox binary from busybox.net.

Then builds `images/initramfs-busybox.cpio.gz`: a minimal initramfs whose
/init mounts /proc, prints the ZERO-SAIL-GUEST-MARKER-OK sentinel on the
serial console, prints `uname -a`, and powers off. The Rust supervisor
(`fgo-emu boot-linux`) boots it under WHPX/KVM/HVF and PASSes iff it sees
the sentinel in the serial log.

Everything lands in images/ (gitignored). Re-running reuses the cache in
images/cache/ unless --force is given.
"""

import argparse
import gzip
import hashlib
import io
import sys
import tarfile
import urllib.request
import zlib
from pathlib import Path

ALPINE_REPO = "https://dl-cdn.alpinelinux.org/alpine/v3.21/main/x86_64"
BUSYBOX_URL = (
    "https://busybox.net/downloads/binaries/1.35.0-x86_64-linux-musl/busybox"
)
MARKER = "ZERO-SAIL-GUEST-MARKER-OK"

INIT_SCRIPT = b"""#!/bin/sh
/bin/busybox mount -t proc proc /proc
/bin/busybox mount -t sysfs sysfs /sys 2>/dev/null
echo "ZERO-SAIL-GUEST-MARKER-BEGIN"
/bin/busybox uname -a
echo "ZERO-SAIL-GUEST-MARKER-OK"
/bin/busybox sync
/bin/busybox poweroff -f
echo "ZERO-SAIL-POWEROFF-FAILED retrying"
/bin/busybox sleep 5
/bin/busybox poweroff -f
while true; do /bin/busybox sleep 60; done
"""


def download(url: str, dest: Path) -> Path:
    dest.parent.mkdir(parents=True, exist_ok=True)
    if dest.exists() and dest.stat().st_size > 0:
        print(f"cache hit: {dest} ({dest.stat().st_size} bytes)")
        return dest
    print(f"downloading {url} -> {dest}")
    req = urllib.request.Request(url, headers={"User-Agent": "fgo-emu-prep"})
    with urllib.request.urlopen(req, timeout=120) as resp, open(dest, "wb") as f:
        while True:
            chunk = resp.read(1 << 20)
            if not chunk:
                break
            f.write(chunk)
    print(f"  {dest.stat().st_size} bytes")
    return dest


def alpine_linux_virt_version() -> tuple[str, int]:
    """(version, size) of linux-virt from the Alpine APKINDEX."""
    print("fetching Alpine APKINDEX ...")
    req = urllib.request.Request(
        f"{ALPINE_REPO}/APKINDEX.tar.gz", headers={"User-Agent": "fgo-emu-prep"}
    )
    with urllib.request.urlopen(req, timeout=60) as resp:
        data = resp.read()
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as tf:
        index = tf.extractfile("APKINDEX").read().decode()
    for block in index.split("\n\n"):
        fields = {}
        for line in block.splitlines():
            if ":" in line:
                k, v = line.split(":", 1)
                fields[k] = v
        if fields.get("P") == "linux-virt":
            return fields["V"], int(fields.get("S", "0") or 0)
    raise RuntimeError("linux-virt not found in APKINDEX")


def iter_gzip_member_tars(data: bytes):
    """Yield decompressed bytes of each concatenated gzip member.

    An .apk is three gzip'd tar archives concatenated (signature, control,
    data), so a plain tarfile pass only sees the first one.
    """
    rest = data
    while rest:
        decomp = zlib.decompressobj(31)  # 31 = gzip container
        chunk = decomp.decompress(rest) + decomp.flush()
        unused = decomp.unused_data
        yield chunk
        if not unused or unused == rest:
            break
        rest = unused


def extract_apk(apk: Path, kernel_out: Path, config_out: Path) -> None:
    data = apk.read_bytes()
    found_kernel = found_config = False
    for chunk in iter_gzip_member_tars(data):
        try:
            tf = tarfile.open(fileobj=io.BytesIO(chunk), mode="r:")
        except tarfile.TarError:
            continue
        for member in tf.getmembers():
            if member.isfile() and member.name == "boot/vmlinuz-virt":
                kernel_out.write_bytes(tf.extractfile(member).read())
                found_kernel = True
            elif member.isfile() and member.name.startswith("boot/config-"):
                config_out.write_bytes(tf.extractfile(member).read())
                found_config = True
    if not found_kernel:
        raise RuntimeError("boot/vmlinuz-virt not found in apk")
    if not found_config:
        raise RuntimeError("boot/config-* not found in apk")


def check_kernel_config(config: Path) -> dict:
    text = config.read_text(errors="replace")
    want = [
        "CONFIG_SERIAL_8250=y",
        "CONFIG_SERIAL_8250_CONSOLE=y",
        "CONFIG_BLK_DEV_INITRD=y",
        "CONFIG_RD_GZIP=y",
        "CONFIG_ACPI=y",
    ]
    result = {}
    for w in want:
        ok = w in text
        result[w] = ok
        print(f"  {'ok ' if ok else 'MISS'} {w}")
    return result


def cpio_entry(name, mode, data=b"", ino=1, nlink=1, rdevmajor=0, rdevminor=0):
    """One newc ('070701') cpio entry, mtime=0, uid/gid=0."""
    namesize = len(name) + 1
    fields = [ino, mode, 0, 0, nlink, 0, len(data), 0, 0, rdevmajor, rdevminor, namesize, 0]
    out = ("070701" + "".join(f"{v:08x}" for v in fields)).encode()
    out += name.encode() + b"\x00"
    out += b"\x00" * ((4 - len(out) % 4) % 4)
    out += data
    out += b"\x00" * ((4 - len(data) % 4) % 4)
    return out


def build_initramfs(busybox_bin: bytes, out: Path) -> None:
    entries = []
    ino = 0

    def add(name, mode, data=b"", nlink=2, rdevmajor=0, rdevminor=0):
        nonlocal ino
        ino += 1
        entries.append(cpio_entry(name, mode, data, ino, nlink, rdevmajor, rdevminor))

    for d in ("bin", "proc", "sys", "dev"):
        add(d, 0o40755)
    # Device nodes the kernel needs before devtmpfs is mounted.
    add("dev/console", 0o020600, nlink=1, rdevmajor=5, rdevminor=1)
    add("dev/null", 0o020666, nlink=1, rdevmajor=1, rdevminor=3)
    add("bin/busybox", 0o100755, busybox_bin, nlink=1)
    for applet in ("sh", "mount", "uname", "poweroff", "sleep", "sync", "cat"):
        add(f"bin/{applet}", 0o120777, b"busybox", nlink=1)
    add("init", 0o100755, INIT_SCRIPT, nlink=1)
    add("TRAILER!!!", 0, nlink=1)

    cpio = b"".join(entries)
    with open(out, "wb") as raw:
        with gzip.GzipFile(filename="", mode="wb", compresslevel=9, mtime=0, fileobj=raw) as gz:
            gz.write(cpio)


def sha256_short(p: Path) -> str:
    return hashlib.sha256(p.read_bytes()).hexdigest()[:16]


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--force", action="store_true", help="re-download even if cached")
    args = ap.parse_args()

    root = Path(__file__).resolve().parent.parent
    images = root / "images"
    cache = images / "cache"
    images.mkdir(parents=True, exist_ok=True)
    cache.mkdir(parents=True, exist_ok=True)

    version, size = alpine_linux_virt_version()
    print(f"alpine linux-virt {version} ({size} bytes)")
    apk = cache / f"linux-virt-{version}.apk"
    if args.force and apk.exists():
        apk.unlink()
    download(f"{ALPINE_REPO}/linux-virt-{version}.apk", apk)
    if size and apk.stat().st_size != size:
        print(f"WARNING: apk size {apk.stat().st_size} != APKINDEX size {size}")

    kernel = images / "vmlinuz-virt"
    config = images / "config-virt"
    extract_apk(apk, kernel, config)
    print(f"kernel: {kernel} ({kernel.stat().st_size} bytes, sha256:{sha256_short(kernel)})")

    print("checking kernel config ...")
    checks = check_kernel_config(config)
    if not all(checks.values()):
        print("ERROR: kernel lacks required built-in options; boot test would not work")
        return 1

    busybox_cache = cache / "busybox"
    if args.force and busybox_cache.exists():
        busybox_cache.unlink()
    download(BUSYBOX_URL, busybox_cache)
    busybox_bin = busybox_cache.read_bytes()
    if busybox_bin[:4] != b"\x7fELF":
        print("ERROR: busybox download is not an ELF binary")
        return 1

    initrd = images / "initramfs-busybox.cpio.gz"
    build_initramfs(busybox_bin, initrd)
    print(f"initrd: {initrd} ({initrd.stat().st_size} bytes, sha256:{sha256_short(initrd)})")
    print(f"initramfs /init prints sentinel: {MARKER}")
    print("\nReady. Boot it with:  cargo run -- boot-linux")
    return 0


if __name__ == "__main__":
    sys.exit(main())
