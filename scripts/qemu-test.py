#!/usr/bin/env python3
"""Robust headless QEMU test harness for rkos.

Boots an ESP image, waits for a prompt on the serial console, injects input,
and checks expectations in the serial log.

usage:
  scripts/qemu-test.py --expect PATTERN [--input-file FILE] [--timeout SEC]
                       [--esp IMG] [--log FILE] [--prompt REGEX]
"""
import argparse
import os
import pathlib
import re
import subprocess
import sys
import time

ROOT = pathlib.Path(__file__).resolve().parent.parent


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--expect", required=True, help="substring that must appear")
    ap.add_argument("--input-file", default=None)
    ap.add_argument("--timeout", type=int, default=120)
    ap.add_argument("--esp", default="build/esp.img")
    ap.add_argument("--log", default="build/qemu-serial.log")
    ap.add_argument("--prompt", default=r"rkos:/> |rkos> ")
    ap.add_argument("--qemu", default=str(ROOT / "tools/qemu"))
    args = ap.parse_args()

    log_path = ROOT / args.log
    log_path.parent.mkdir(parents=True, exist_ok=True)
    vars_copy = ROOT / "build/vars-test.fd"
    vars_copy.write_bytes((ROOT / "tools/firmware/AAVMF_VARS.fd").read_bytes())

    cmd = [
        args.qemu, "-M", "virt", "-cpu", "cortex-a57", "-smp", "2", "-m", str(int(__import__("os").environ.get("RKOS_RAM", "4096"))),
        "-nographic",
        "-drive", f"if=pflash,format=raw,unit=0,file={ROOT / 'tools/firmware/AAVMF_CODE.fd'},readonly=on",
        "-drive", f"if=pflash,format=raw,unit=1,file={vars_copy}",
        "-drive", f"format=raw,file={ROOT / args.esp},if=none,id=esp,readonly=on",
        "-device", "virtio-blk-device,drive=esp",
    ]
    inp = b""
    if args.input_file:
        inp = (ROOT / args.input_file).read_bytes()

    with open(log_path, "wb") as log:
        qemu = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=log, stderr=subprocess.STDOUT)
        deadline = time.time() + args.timeout
        sent = not inp
        prompt_seen_at = None
        data = b""
        try:
            while time.time() < deadline:
                if qemu.poll() is not None:
                    break
                log.flush()
                data = log_path.read_bytes()
                if not sent and prompt_seen_at is None and re.search(args.prompt, data.decode("utf-8", "replace")):
                    prompt_seen_at = time.time()
                if not sent and prompt_seen_at and time.time() - prompt_seen_at > 1.0:
                    qemu.stdin.write(inp + b"\r")
                    qemu.stdin.flush()
                    sent = True
                if args.expect.encode() in data and sent:
                    break
                time.sleep(0.2)
        finally:
            qemu.stdin.close()
            qemu.terminate()
            try:
                qemu.wait(timeout=5)
            except subprocess.TimeoutExpired:
                qemu.kill()

    text = log_path.read_text(errors="replace").replace("\r", "")
    ok = args.expect in text
    tail = "\n".join(text.splitlines()[-30:])
    print(tail)
    if not ok:
        print(f"FAIL: did not see {args.expect!r}", file=sys.stderr)
        return 1
    print(f"PASS: saw {args.expect!r}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
