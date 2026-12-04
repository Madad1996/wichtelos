#!/usr/bin/env python3
"""Send RFB pointer events (absolute) to a QEMU VNC server.

usage: vnc-mouse.py <port> [x y [button]] ...
       vnc-mouse.py 5955 200 150 0 600 300 1 600 300 0
Each triple is (x, y, button-mask); mask 0 = no button, 1 = left pressed.
"""
import socket
import struct
import sys
import time


def recv_exact(s, n):
    buf = b""
    while len(buf) < n:
        chunk = s.recv(n - len(buf))
        if not chunk:
            raise ConnectionError("closed")
        buf += chunk
    return buf


def connect(port):
    s = socket.create_connection(("127.0.0.1", port), timeout=5)
    s.settimeout(5)
    if not recv_exact(s, 12).startswith(b"RFB "):
        raise SystemExit("not an RFB server")
    s.sendall(b"RFB 003.008\n")
    n = recv_exact(s, 1)[0]
    types = recv_exact(s, n)
    if 1 not in types:
        raise SystemExit("no-auth not offered")
    s.sendall(bytes([1]))
    if struct.unpack(">I", recv_exact(s, 4))[0] != 0:
        raise SystemExit("security failure")
    s.sendall(bytes([1]))
    recv_exact(s, 4 + 16)
    name_len = struct.unpack(">I", recv_exact(s, 4))[0]
    recv_exact(s, name_len)
    # Without SetEncodings QEMU treats pointer events as relative; a virtio
    # tablet only understands absolute events. PointerTypeChange (-257) tells
    # QEMU the client sends absolute coordinates.
    encodings = [-257, 0]
    payload = struct.pack(">H", len(encodings)) + b"".join(
        struct.pack(">i", e) for e in encodings
    )
    s.sendall(struct.pack(">BBH", 2, 0, len(encodings)) + b"".join(
        struct.pack(">i", e) for e in encodings
    ))
    time.sleep(0.2)
    return s


def pointer(s, x, y, mask=0):
    s.sendall(struct.pack(">BBHH", 5, mask, x & 0xFFFF, y & 0xFFFF))
    time.sleep(0.08)


def main():
    args = [int(v) for v in sys.argv[1:]]
    port, rest = args[0], args[1:]
    s = connect(port)
    triples = [rest[i:i + 3] for i in range(0, len(rest) - 2, 3)]
    for x, y, mask in triples:
        pointer(s, x, y, mask)
        print(f"pointer {x},{y} mask={mask}", flush=True)
    s.close()


if __name__ == "__main__":
    main()
