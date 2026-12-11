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

The same initramfs doubles as the one-shot Android data-disk formatter:
with `zero-sail-format-data` on the kernel cmdline, /init insmods the
embedded sd_mod.ko (Alpine builds CONFIG_BLK_DEV_SD as a module), writes a
single-partition MBR on /dev/sda by hand (BusyBox fdisk would be
interactive), formats partition 1 ext4 with the embedded real e2fsprogs
mke2fs (BusyBox's mke2fs is ext2-only; used as fallback), prints
ZERO-SAIL-DATA-FORMATTED, and powers off.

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
# Optional one-shot mode (zero-sail `format-data-disk` flow): if the kernel
# cmdline contains zero-sail-format-data, make /dev/sda1 an ext4 filesystem
# and power off. Phase 1 (no partition yet): insmod sd_mod, hand-write a
# single-partition MBR (BusyBox fdisk would be interactive), try a partition
# reread, else reboot so the kernel registers the partition at boot.
# Phase 2 (/dev/sda1 present): format with real e2fsprogs mke2fs (BusyBox
# mke2fs is ext2-only fallback). NEVER runs for boot-linux (no cmdline token).
if /bin/busybox grep -q zero-sail-format-data /proc/cmdline; then
	echo "ZERO-SAIL-FORMAT-DATA-BEGIN"
	do_format() {
		ok=0
		if [ -x /sbin/mke2fs ]; then
			/sbin/mke2fs -t ext4 -F /dev/sda1 && ok=1
		fi
		if [ $ok -eq 0 ]; then
			/bin/busybox mke2fs /dev/sda1 && ok=1
		fi
		if [ $ok -eq 1 ]; then
			/bin/busybox sync
			echo "ZERO-SAIL-DATA-FORMATTED"
		else
			echo "ZERO-SAIL-DATA-FORMAT-FAILED"
		fi
	}
	/bin/busybox mount -t devtmpfs devtmpfs /dev
	/bin/busybox insmod /sd_mod.ko
	i=0
	while [ ! -b /dev/sda -a $i -lt 30 ]; do /bin/busybox sleep 1; i=$((i + 1)); done
	i=0
	while [ ! -b /dev/sda1 -a $i -lt 5 ]; do /bin/busybox sleep 1; i=$((i + 1)); done
	if [ -b /dev/sda1 ]; then
		do_format
	else
		n=$(cat /sys/block/sda/size 2>/dev/null)
		p=$((n - 2048))
		echo "disk sectors=$n partition sectors=$p"
		/bin/busybox dd if=/dev/zero of=/dev/sda bs=512 count=1
		/bin/busybox printf '\\000\\000\\002\\000\\203\\376\\377\\377\\000\\010\\000\\000' | /bin/busybox dd of=/dev/sda bs=1 seek=446 conv=notrunc
		i=0
		while [ $i -lt 4 ]; do
			b=$(/bin/busybox printf '\\\\%03o' $(((p >> (i * 8)) & 255)))
			/bin/busybox printf "$b" | /bin/busybox dd of=/dev/sda bs=1 seek=$((458 + i)) conv=notrunc
			i=$((i + 1))
		done
		/bin/busybox printf '\\125\\252' | /bin/busybox dd of=/dev/sda bs=1 seek=510 conv=notrunc
		/bin/busybox sync
		echo READBACK-ENTRY; /bin/busybox dd if=/dev/sda bs=1 skip=446 count=66 | /bin/busybox od -An -tx1; echo READBACK-SIG; /bin/busybox dd if=/dev/sda bs=1 skip=510 count=2 | /bin/busybox od -An -tx1
		echo "MBR written; trying partition reread"
		/bin/busybox blockdev --rereadpt /dev/sda
		/bin/busybox sleep 1
		if [ -b /dev/sda1 ]; then
			do_format
		else
			echo "ZERO-SAIL-MBR-WRITTEN"
			/bin/busybox sync
		fi
	fi
	/bin/busybox poweroff -f
	/bin/busybox sleep 5
	/bin/busybox poweroff -f
	while true; do /bin/busybox sleep 60; done
fi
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


def alpine_package_version(name: str) -> tuple[str, int]:
    print(f"fetching Alpine APKINDEX for {name} ...")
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
        if fields.get("P") == name:
            return fields["V"], int(fields.get("S", "0") or 0)
    raise RuntimeError(f"{name} not found in APKINDEX")


def alpine_linux_virt_version() -> tuple[str, int]:
    """(version, size) of linux-virt from the Alpine APKINDEX."""
    return alpine_package_version("linux-virt")


def fetch_apk(name: str, cache: Path, force: bool = False) -> Path:
    version, size = alpine_package_version(name)
    print(f"alpine {name} {version} ({size} bytes)")
    apk = cache / f"{name}-{version}.apk"
    if force and apk.exists():
        apk.unlink()
    download(f"{ALPINE_REPO}/{name}-{version}.apk", apk)
    if size and apk.stat().st_size != size:
        print(f"WARNING: apk size {apk.stat().st_size} != APKINDEX size {size}")
    return apk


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


def apk_members(data: bytes):
    """Yield (name, tar_mode, payload, is_symlink) for every apk member.

    payload is file bytes for regular files, the link target for symlinks.
    """
    for chunk in iter_gzip_member_tars(data):
        try:
            tf = tarfile.open(fileobj=io.BytesIO(chunk), mode="r:")
        except tarfile.TarError:
            continue
        for member in tf.getmembers():
            if member.isfile():
                yield member.name, member.mode, tf.extractfile(member).read(), False
            elif member.issym():
                yield member.name, member.mode, member.linkname.encode(), True


def extract_apk(apk: Path, kernel_out: Path, config_out: Path) -> bytes:
    """Extract kernel+config; return decompressed sd_mod.ko bytes."""
    data = apk.read_bytes()
    found_kernel = found_config = False
    sd_mod = None
    for name, _mode, payload, is_sym in apk_members(data):
        if is_sym:
            continue
        if name == "boot/vmlinuz-virt":
            kernel_out.write_bytes(payload)
            found_kernel = True
        elif name.startswith("boot/config-"):
            config_out.write_bytes(payload)
            found_config = True
        elif name.endswith("/drivers/scsi/sd_mod.ko.gz"):
            sd_mod = gzip.decompress(payload)
        elif name.endswith("/drivers/scsi/sd_mod.ko"):
            sd_mod = payload
    if not found_kernel:
        raise RuntimeError("boot/vmlinuz-virt not found in apk")
    if not found_config:
        raise RuntimeError("boot/config-* not found in apk")
    if sd_mod is None:
        raise RuntimeError("drivers/scsi/sd_mod.ko not found in apk")
    return sd_mod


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


def build_initramfs(busybox_bin: bytes, sd_mod: bytes, extras: dict, out: Path) -> None:
    entries = []
    ino = 0

    def add(name, mode, data=b"", nlink=2, rdevmajor=0, rdevminor=0):
        nonlocal ino
        ino += 1
        entries.append(cpio_entry(name, mode, data, ino, nlink, rdevmajor, rdevminor))

    for d in ("bin", "proc", "sys", "dev", "lib", "sbin"):
        add(d, 0o40755)
    # Device nodes the kernel needs before devtmpfs is mounted.
    add("dev/console", 0o020600, nlink=1, rdevmajor=5, rdevminor=1)
    add("dev/null", 0o020666, nlink=1, rdevmajor=1, rdevminor=3)
    add("bin/busybox", 0o100755, busybox_bin, nlink=1)
    for applet in ("sh", "mount", "uname", "poweroff", "sleep", "sync", "cat"):
        add(f"bin/{applet}", 0o120777, b"busybox", nlink=1)
    # Formatter-mode payloads: sd_mod.ko (insmod'ed by /init) and the real
    # e2fsprogs mke2fs + its musl libraries (extras: name -> (mode, data)).
    add("sd_mod.ko", 0o100644, sd_mod, nlink=1)
    for name in sorted(extras):
        mode, data = extras[name]
        add(name, mode, data, nlink=1)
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
    sd_mod = extract_apk(apk, kernel, config)
    print(f"kernel: {kernel} ({kernel.stat().st_size} bytes, sha256:{sha256_short(kernel)})")
    print(f"sd_mod.ko: {len(sd_mod)} bytes (decompressed)")

    # Real ext4 formatter for the data-disk mode: e2fsprogs mke2fs + libs.
    extras = {}

    def collect(apk_path: Path, wanted):
        for name, mode, payload, is_sym in apk_members(apk_path.read_bytes()):
            if not any(name == w or name.startswith(w) for w in wanted):
                continue
            cpio_mode = 0o120777 if is_sym else (0o100000 | (mode & 0o7777))
            # Alpine puts libs in usr/lib; the initramfs loader path is /lib.
            dest = name[4:] if name.startswith("usr/") else name
            extras[dest] = (cpio_mode, payload)

    collect(
        fetch_apk("e2fsprogs", cache, args.force),
        ("sbin/mke2fs", "usr/sbin/mke2fs"),
    )
    # Alpine splits shared libs into subpackages.
    collect(fetch_apk("e2fsprogs-libs", cache, args.force), ("usr/lib/libext2fs.so", "usr/lib/libe2p.so", "usr/lib/libss.so"))
    collect(fetch_apk("libblkid", cache, args.force), ("usr/lib/libblkid.so.1",))
    collect(fetch_apk("libmount", cache, args.force), ("usr/lib/libmount.so.1", "usr/lib/libsmartcols.so.1"))
    collect(fetch_apk("libuuid", cache, args.force), ("usr/lib/libuuid.so.1",))
    collect(fetch_apk("libcom_err", cache, args.force), ("usr/lib/libcom_err.so.2",))
    collect(fetch_apk("libeconf", cache, args.force), ("usr/lib/libeconf.so.0",))
    collect(
        fetch_apk("musl", cache, args.force),
        ("lib/ld-musl-x86_64.so.1", "lib/libc.musl-x86_64.so.1"),
    )
    print(f"formatter extras: {sorted(extras)}")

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
    build_initramfs(busybox_bin, sd_mod, extras, initrd)
    print(f"initrd: {initrd} ({initrd.stat().st_size} bytes, sha256:{sha256_short(initrd)})")
    print(f"initramfs /init prints sentinel: {MARKER}")
    print("\nReady. Boot it with:  cargo run -- boot-linux")
    return 0


if __name__ == "__main__":
    sys.exit(main())
