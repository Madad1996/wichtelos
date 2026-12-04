#!/usr/bin/env python3
"""Send HMP commands to the QEMU monitor of the x86 test image.

usage: scripts/x86-screendump.py <monitor.sock> <ppm-path>

Connects to the Unix monitor socket, issues `screendump <path>`, waits until
the monitor prompt returns (or the timeout expires), then exits 0 if the PPM
file exists. Used by scripts/test-x86.sh; avoids a dependency on socat.
"""

import os
import socket
import sys
import time


def main() -> int:
    if len(sys.argv) != 3:
        print("usage: x86-screendump.py <monitor.sock> <ppm-path>", file=sys.stderr)
        return 2
    sock_path, ppm_path = sys.argv[1], sys.argv[2]
    if os.path.exists(ppm_path):
        os.unlink(ppm_path)

    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.settimeout(5)
    sock.connect(sock_path)
    # Drain the banner/prompt.
    time.sleep(0.2)
    try:
        sock.recv(65536)
    except socket.timeout:
        pass

    sock.sendall(f"screendump {ppm_path}\n".encode())
    deadline = time.time() + 5
    buf = b""
    while time.time() < deadline:
        try:
            chunk = sock.recv(65536)
        except socket.timeout:
            break
        if not chunk:
            break
        buf += chunk
        if b"(qemu)" in buf:
            break
    sock.close()

    # Give QEMU a moment to flush the file to disk.
    for _ in range(50):
        if os.path.exists(ppm_path) and os.path.getsize(ppm_path) > 0:
            return 0
        time.sleep(0.1)
    print(f"x86-screendump: {ppm_path} was not created", file=sys.stderr)
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
