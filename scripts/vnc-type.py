#!/usr/bin/env python3
"""Type text into a QEMU VNC server (RFB 3.8, no auth), then Enter.

usage: vnc-type.py [port] [text]
Exit code 0 when the handshake+sends succeeded.
"""
import socket
import struct
import sys
import time

argv = sys.argv[1:]
delay = 0.04
if "--delay" in argv:
    at = argv.index("--delay")
    try:
        delay = float(argv[at + 1])
    except (IndexError, ValueError):
        raise SystemExit("--delay needs seconds")
    del argv[at:at + 2]
no_enter = "--no-enter" in argv
args = [a for a in argv if not a.startswith("--")]
port = int(args[0]) if args else 5901
text = args[1] if len(args) > 1 else "help"

KEYS = {
    " ": 0x20, "-": 0x2d, "_": 0x5f, ".": 0x2e, "/": 0x2f, ">": 0x3e, "<": 0x3c,
    "*": 0x2a, "+": 0x2b, "=": 0x3d, ",": 0x2c, ":": 0x3a, ";": 0x3b,
}


def keysym(ch: str) -> int:
    if ch in KEYS:
        return KEYS[ch]
    if "a" <= ch <= "z" or "0" <= ch <= "9":
        return ord(ch)
    raise ValueError(f"no keysym for {ch!r}")


def recv_exact(s: socket.socket, n: int) -> bytes:
    buf = b""
    while len(buf) < n:
        chunk = s.recv(n - len(buf))
        if not chunk:
            raise ConnectionError("connection closed")
        buf += chunk
    return buf


def main() -> int:
    s = socket.create_connection(("127.0.0.1", port), timeout=5)
    s.settimeout(5)
    banner = recv_exact(s, 12)
    if not banner.startswith(b"RFB "):
        raise SystemExit(f"not an RFB server: {banner!r}")
    s.sendall(b"RFB 003.008\n")
    n_types = recv_exact(s, 1)[0]
    types = recv_exact(s, n_types)
    if 1 not in types:
        raise SystemExit(f"server does not offer no-auth (types={list(types)})")
    s.sendall(bytes([1]))
    sec = struct.unpack(">I", recv_exact(s, 4))[0]
    if sec != 0:
        raise SystemExit(f"security result {sec}")
    s.sendall(bytes([1]))  # shared
    width, height = struct.unpack(">HH", recv_exact(s, 4))
    recv_exact(s, 16)  # pixel format
    name_len = struct.unpack(">I", recv_exact(s, 4))[0]
    recv_exact(s, name_len)
    print(f"connected {width}x{height}", flush=True)

    def key(ksym: int, down: bool) -> None:
        s.sendall(struct.pack(">BBHI", 4, 1 if down else 0, 0, ksym))
        time.sleep(0.03)

    for ch in text:
        ks = keysym(ch)
        key(ks, True)
        key(ks, False)
        time.sleep(delay)
    if not no_enter:
        key(0xFF0D, True)  # Return
        key(0xFF0D, False)
    time.sleep(0.2)
    print(f"typed {text!r}" + ("" if no_enter else " + Enter"), flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
