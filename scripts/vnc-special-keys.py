#!/usr/bin/env python3
"""Send special keys (F1..F12, Ctrl combos, arrows, ...) to a QEMU VNC server.

usage: vnc-special-keys.py <port> TOKEN [TOKEN ...]

Tokens are case-insensitive:
  F1..F12, Up, Down, Left, Right, Home, End, Delete, Escape, Tab, Enter,
  Backspace, CTRL-C, CTRL-D, CTRL-L, CTRL-R

The script performs the same RFB 3.8 no-auth handshake as `vnc-type.py` and
sends one down/up pair per token (Ctrl combos send Ctrl down, the letter, and
Ctrl up). Exit code 0 when the handshake and all sends succeeded.
"""
import socket
import struct
import sys
import time

# RFB keysyms (X11 / RFC 6143), F1 = 0xFFBE .. F12 = 0xFFC9.
KEYSYMS = {
    "F1": 0xFFBE,
    "F2": 0xFFBF,
    "F3": 0xFFC0,
    "F4": 0xFFC1,
    "F5": 0xFFC2,
    "F6": 0xFFC3,
    "F7": 0xFFC4,
    "F8": 0xFFC5,
    "F9": 0xFFC6,
    "F10": 0xFFC7,
    "F11": 0xFFC8,
    "F12": 0xFFC9,
    "UP": 0xFF52,
    "DOWN": 0xFF54,
    "LEFT": 0xFF51,
    "RIGHT": 0xFF53,
    "HOME": 0xFF50,
    "END": 0xFF57,
    "DELETE": 0xFFFF,
    "ESCAPE": 0xFF1B,
    "TAB": 0xFF09,
    "ENTER": 0xFF0D,
    "BACKSPACE": 0xFF08,
}

CTRL_L = 0xFFE3
CTRL_COMBOS = {
    "CTRL-C": ord("c"),
    "CTRL-D": ord("d"),
    "CTRL-L": ord("l"),
    "CTRL-R": ord("r"),
}


def recv_exact(sock, n):
    buf = b""
    while len(buf) < n:
        chunk = sock.recv(n - len(buf))
        if not chunk:
            raise ConnectionError("connection closed")
        buf += chunk
    return buf


def connect(port):
    sock = socket.create_connection(("127.0.0.1", port), timeout=5)
    sock.settimeout(5)
    banner = recv_exact(sock, 12)
    if not banner.startswith(b"RFB "):
        raise SystemExit(f"not an RFB server: {banner!r}")
    sock.sendall(b"RFB 003.008\n")
    n_types = recv_exact(sock, 1)[0]
    types = recv_exact(sock, n_types)
    if 1 not in types:
        raise SystemExit(f"server does not offer no-auth (types={list(types)})")
    sock.sendall(bytes([1]))
    if struct.unpack(">I", recv_exact(sock, 4))[0] != 0:
        raise SystemExit("security result != 0")
    sock.sendall(bytes([1]))  # shared
    width, height = struct.unpack(">HH", recv_exact(sock, 4))
    recv_exact(sock, 16)  # pixel format
    name_len = struct.unpack(">I", recv_exact(sock, 4))[0]
    recv_exact(sock, name_len)
    print(f"connected {width}x{height}", flush=True)
    return sock


def send_key(sock, keysym, down):
    sock.sendall(struct.pack(">BBHI", 4, 1 if down else 0, 0, keysym))
    time.sleep(0.04)


def main():
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    if len(args) < 2:
        raise SystemExit(__doc__)
    port = int(args[0])
    tokens = args[1:]
    sock = connect(port)
    try:
        for token in tokens:
            upper = token.upper()
            if upper in CTRL_COMBOS:
                letter = CTRL_COMBOS[upper]
                send_key(sock, CTRL_L, True)
                send_key(sock, letter, True)
                send_key(sock, letter, False)
                send_key(sock, CTRL_L, False)
            elif upper in KEYSYMS:
                keysym = KEYSYMS[upper]
                send_key(sock, keysym, True)
                send_key(sock, keysym, False)
            else:
                raise SystemExit(f"unknown key token {token!r}")
            time.sleep(0.05)
        time.sleep(0.2)
    finally:
        sock.close()
    print("sent " + " ".join(tokens), flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
