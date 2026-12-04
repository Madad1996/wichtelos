#!/usr/bin/env python3
"""Minimal RFB (VNC) key injection for QEMU's built-in VNC server (no auth)."""
import socket
import struct
import time

KEYS = {
    " ": 0x20, "-": 0x2d, "_": 0x5f, ".": 0x2e, "/": 0x2f, ">": 0x3e, "<": 0x3c,
    "*": 0x2a, "+": 0x2b, "=": 0x3d, ",": 0x2c, ":": 0x3a, ";": 0x3b,
}


def keysym(ch: str) -> int:
    if ch in KEYS:
        return KEYS[ch]
    if ch.isdigit():
        return ord(ch)
    if "a" <= ch.lower() <= "z":
        return ord(ch.lower())
    raise ValueError(f"no keysym for {ch!r}")


def _recv(s, n):
    buf = b""
    while len(buf) < n:
        chunk = s.recv(n - len(buf))
        if not chunk:
            raise ConnectionError("VNC connection closed")
        buf += chunk
    return buf


def connect(port, host="127.0.0.1", timeout=5):
    s = socket.create_connection((host, port), timeout=timeout)
    s.settimeout(timeout)
    banner = _recv(s, 12)
    if not banner.startswith(b"RFB "):
        raise ConnectionError(f"not an RFB server: {banner!r}")
    s.sendall(b"RFB 003.008\n")
    n = _recv(s, 1)[0]
    types = _recv(s, n)
    if 1 not in types:
        raise ConnectionError("server does not offer no-auth")
    s.sendall(bytes([1]))
    res = struct.unpack(">I", _recv(s, 4))[0]
    if res != 0:
        raise ConnectionError(f"security result {res}")
    s.sendall(bytes([1]))  # shared desktop
    _recv(s, 4)  # width/height
    _recv(s, 16)  # pixel format
    nlen = struct.unpack(">I", _recv(s, 4))[0]
    _recv(s, nlen)
    return s


def send_text(s, text, enter=True, per_key_delay=0.04):
    def key(ks, down):
        s.sendall(struct.pack(">BBHI", 4, 1 if down else 0, 0, ks))
        time.sleep(0.03)

    for ch in text:
        ks = keysym(ch)
        key(ks, True)
        key(ks, False)
        time.sleep(per_key_delay)
    if enter:
        key(0xFF0D, True)
        key(0xFF0D, False)
    time.sleep(0.2)


def type_into(port, text, enter=True, host="127.0.0.1"):
    s = connect(port, host)
    try:
        send_text(s, text, enter=enter)
    finally:
        s.close()
