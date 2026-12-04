#!/usr/bin/env python3
"""Build the rkos BusyBox initramfs as a plain POSIX ustar archive.

The archive is not compressed and consists of 512-byte blocks:

    header (512 B) | file data (padded to 512 B) | ... | 2 x zero block

Every header uses the POSIX ustar layout: name[100], mode[8], uid[8], gid[8],
size[12], mtime[12], chksum[8], typeflag[1], linkname[100], magic "ustar\\0",
version "00", uname[32], gname[32], devmajor[8], devminor[8], prefix[155].
Fields are octal, NUL-terminated; the checksum is the byte sum with the
checksum field itself replaced by spaces ("%06o\\0 ").

The output is deterministic (mtime 0, uid/gid 0, fixed entry order) so the
SHA256 only changes when a file or permission changes.

Layout produced by default:

    /bin/busybox            0755  Alpine busybox.static (static-pie)
    /bin/sh                 0755  copy of busybox (exec without symlinks)
    /bin/ls /bin/cat /bin/echo /bin/mkdir   copies of busybox (optional)
    /init                   0755  copy of busybox (see note below)
    /bin/hello              0755  Rust std musl test program
    /bin/syscall-hello      0755  raw svc #0 test program
    /etc/passwd             0644
    /etc/group              0644
    /dev/console            0600  empty

Note on /init: BusyBox selects its applet from argv[0]. A copy invoked as
"/init" runs the *init* applet, not the shell. The rkos kernel should either
exec /bin/sh as the first process (argv[0] = "sh") or pass argv[0] = "sh" when
it execs /init. Both files are present so either approach works.

usage:
    python3 scripts/make-ustar.py [--output FILE] [--busybox FILE]
                                  [--hello FILE] [--syscall-hello FILE]
                                  [--minimal] [--no-test-programs]
                                  [--strict] [--quiet]
"""

from __future__ import annotations

import argparse
import hashlib
import io
import pathlib
import sys
import tarfile

BLOCK = 512
ROOT = pathlib.Path(__file__).resolve().parent.parent

DIR_MODE = 0o755
EXEC_MODE = 0o755
FILE_MODE = 0o644
CONSOLE_MODE = 0o600
# Fixed timestamp: reproducible archives.
MTIME = 0


class UstarError(Exception):
    pass


def _octal(value: int, width: int) -> bytes:
    """Right-aligned octal number with a trailing NUL (POSIX style)."""
    digits = width - 1
    text = f"{value:0{digits}o}"
    if len(text) > digits:
        raise UstarError(f"value {value} does not fit into {digits} octal digits")
    return text.encode("ascii") + b"\0"


def _split_name(name: str) -> tuple[bytes, bytes]:
    """Split a path into ustar name (<=100 bytes) and prefix (<=155 bytes)."""
    raw = name.encode("utf-8")
    if len(raw) <= 100:
        return raw, b""
    # Split at a slash so that name stays <=100 and prefix <=155.
    for cut in range(len(raw) - 100, len(raw)):
        if raw[cut : cut + 1] == b"/":
            name_part = raw[cut + 1 :]
            prefix = raw[:cut]
            if len(name_part) <= 100 and len(prefix) <= 155:
                return name_part, prefix
    raise UstarError(f"path too long for ustar: {name}")


def header(name: str, mode: int, size: int, typeflag: bytes) -> bytes:
    if len(typeflag) != 1:
        raise UstarError("typeflag must be one byte")
    name_part, prefix = _split_name(name)
    h = bytearray(BLOCK)
    h[0 : len(name_part)] = name_part
    h[100:108] = _octal(mode & 0o7777, 8)   # mode
    h[108:116] = _octal(0, 8)               # uid
    h[116:124] = _octal(0, 8)               # gid
    h[124:136] = _octal(size, 12)           # size
    h[136:148] = _octal(MTIME, 12)          # mtime
    h[148:156] = b" " * 8               # checksum placeholder
    h[156:157] = typeflag               # typeflag: '0' file, '5' directory
    h[157:257] = b"\0" * 100            # linkname
    h[257:263] = b"ustar\0"             # magic
    h[263:265] = b"00"                  # version
    h[265:269] = b"root"                # uname
    h[297:301] = b"root"                # gname
    h[329:337] = _octal(0, 8)               # devmajor
    h[337:345] = _octal(0, 8)               # devminor
    h[345 : 345 + len(prefix)] = prefix  # prefix
    # Checksum with the checksum field treated as spaces.
    checksum = sum(h)
    h[148:156] = f"{checksum:06o}\0 ".encode("ascii")
    return bytes(h)


def pad(data: bytearray) -> None:
    remainder = len(data) % BLOCK
    if remainder:
        data.extend(b"\0" * (BLOCK - remainder))


class Entry:
    __slots__ = ("path", "data", "mode", "is_dir")

    def __init__(self, path: str, data: bytes = b"", mode: int = FILE_MODE, is_dir: bool = False):
        self.path = path
        self.data = data
        self.mode = mode
        self.is_dir = is_dir


def build(entries: list[Entry]) -> bytes:
    out = bytearray()
    for entry in entries:
        name = entry.path
        if entry.is_dir:
            out.extend(header(name.rstrip("/") + "/", entry.mode, 0, b"5"))
        else:
            out.extend(header(name, entry.mode, len(entry.data), b"0"))
            out.extend(entry.data)
            pad(out)
    out.extend(b"\0" * (2 * BLOCK))
    return bytes(out)


def verify(data: bytes) -> None:
    """Re-read the archive with Python's tarfile and check sizes/content."""
    if len(data) % BLOCK:
        raise UstarError("archive size is not a multiple of 512")
    if data[-1024:] != b"\0" * 1024:
        raise UstarError("archive does not end with two zero blocks")
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:") as tf:
        members = tf.getmembers()
        if not members:
            raise UstarError("archive has no members")
        for member in members:
            if member.isdir():
                continue
            payload = tf.extractfile(member)
            if payload is None:
                raise UstarError(f"cannot read member {member.name}")
            payload.read()


def read_file(path: pathlib.Path) -> bytes:
    try:
        return path.read_bytes()
    except OSError as error:
        raise UstarError(f"cannot read {path}: {error}") from error


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--output", default="tools/busybox/initramfs-ustar", help="archive to write")
    ap.add_argument("--busybox", default="tools/busybox/aarch64/busybox")
    ap.add_argument("--hello", default="tools/busybox/aarch64/hello")
    ap.add_argument("--syscall-hello", default="tools/busybox/aarch64/syscall-hello")
    ap.add_argument("--minimal", action="store_true",
                    help="omit the /bin/{ls,cat,echo,mkdir} busybox copies")
    ap.add_argument("--no-test-programs", action="store_true",
                    help="omit /bin/hello and /bin/syscall-hello")
    ap.add_argument("--strict", action="store_true",
                    help="fail when an optional input file is missing")
    ap.add_argument("--quiet", action="store_true")
    args = ap.parse_args(argv)

    def resolve(value: str) -> pathlib.Path:
        path = pathlib.Path(value)
        return path if path.is_absolute() else ROOT / path

    output = resolve(args.output)
    busybox_path = resolve(args.busybox)
    hello_path = resolve(args.hello)
    syscall_hello_path = resolve(args.syscall_hello)

    if not busybox_path.is_file():
        print(f"make-ustar: error: missing {busybox_path} (run scripts/fetch-busybox.sh)",
              file=sys.stderr)
        return 1
    busybox = read_file(busybox_path)

    entries: list[Entry] = [
        Entry("bin", is_dir=True, mode=DIR_MODE),
        Entry("etc", is_dir=True, mode=DIR_MODE),
        Entry("dev", is_dir=True, mode=DIR_MODE),
        Entry("bin/busybox", busybox, EXEC_MODE),
        # Copies, not symlinks: the rkos vfs/initramfs reader has no symlink
        # support yet and execve must find a real file.
        Entry("bin/sh", busybox, EXEC_MODE),
        Entry("init", busybox, EXEC_MODE),
    ]
    if not args.minimal:
        for applet in ("ls", "cat", "echo", "mkdir"):
            entries.append(Entry(f"bin/{applet}", busybox, EXEC_MODE))
    if not args.no_test_programs:
        for path, label in ((hello_path, "hello"), (syscall_hello_path, "syscall-hello")):
            if path.is_file():
                entries.append(Entry(f"bin/{label}", read_file(path), EXEC_MODE))
            elif args.strict:
                print(f"make-ustar: error: missing {path} (run scripts/fetch-busybox.sh)",
                      file=sys.stderr)
                return 1
            else:
                print(f"make-ustar: warning: {path} missing, skipping /bin/{label}",
                      file=sys.stderr)
    entries.extend([
        Entry("etc/passwd", b"root:x:0:0:root:/root:/bin/sh\n", FILE_MODE),
        Entry("etc/group", b"root:x:0:\n", FILE_MODE),
        # Empty character-device placeholder: the kernel maps /dev/console to
        # the console/tty; the archive format itself has no device nodes.
        Entry("dev/console", b"", CONSOLE_MODE),
    ])

    data = build(entries)
    try:
        verify(data)
    except (UstarError, tarfile.TarError) as error:
        print(f"make-ustar: error: self-check failed: {error}", file=sys.stderr)
        return 1

    output.parent.mkdir(parents=True, exist_ok=True)
    tmp = output.with_name(output.name + ".tmp")
    tmp.write_bytes(data)
    tmp.replace(output)

    digest = hashlib.sha256(data).hexdigest()
    if not args.quiet:
        print(f"initramfs: {output}")
        print(f"  entries: {len(entries)} ({sum(1 for e in entries if e.is_dir)} dirs, "
              f"{sum(1 for e in entries if not e.is_dir)} files)")
        print(f"  size:    {len(data)} bytes ({len(data) / (1024 * 1024):.2f} MiB, "
              f"{len(data) // BLOCK} blocks)")
        print(f"  sha256:  {digest}")
        print("  contents:")
        for entry in entries:
            kind = "dir " if entry.is_dir else "file"
            print(f"    {kind} {entry.mode:04o} {len(entry.data):>9}  /{entry.path.lstrip('/')}")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except UstarError as error:
        print(f"make-ustar: error: {error}", file=sys.stderr)
        sys.exit(1)
