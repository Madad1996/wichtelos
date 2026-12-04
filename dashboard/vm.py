#!/usr/bin/env python3
"""Supervisor for the rkos browser VM.

One QEMU instance is started with VNC exposed as a WebSocket (for noVNC) plus
an HMP monitor socket.  A small daemon thread keeps a PNG screenshot fresh in
.live/ so the dashboard has a fallback when noVNC is not connected.

Pure stdlib, no third-party packages.  Everything is best-effort: the HTTP
server must never die because QEMU is missing, a port is taken or the image is
locked.

Environment (all optional):
  RKOS_DASH_PORT     dashboard port; non-8787 gets isolated runtime files
  RKOS_VM_WS_PORT    QEMU WebSocket VNC port       (default 5701)
  RKOS_VM_VNC_PORT   QEMU RFB port                 (default 5901)
  RKOS_VM_ESP        source ESP image               (default build/esp.img)
  RKOS_VM_ESP_COPY   browser copy                   (default build/esp-browser.img)
  RKOS_VM_VARS_COPY  browser NVRAM copy             (default build/vars-browser.fd)
  RKOS_VM_MONITOR    HMP unix socket                (default build/monitor.sock)
  RKOS_VM_SERIAL     serial log                     (default .live/serial.log)
  RKOS_VM_DISK       persistent data disk           (default build/disk.img)
  RKOS_VM_LOG        QEMU stdout/stderr log         (default .live/vm.log)
  RKOS_VM_PID        pid file                       (default .live/run/vm-browser.pid)

QEMU derives its WebSocket port from the VNC display: ws = rfb - 200.  Both
ports may be set, but they must agree, otherwise startup reports a clear error
instead of serving a URL that can never work.
"""
from __future__ import annotations

import os
import pathlib
import re
import shutil
import signal
import socket
import struct
import subprocess
import threading
import time
import zlib

ROOT = pathlib.Path(__file__).resolve().parent.parent
LIVE = ROOT / ".live"
BUILD = ROOT / "build"
QEMU = ROOT / "tools/qemu"
FIRMWARE_CODE = ROOT / "tools/firmware/AAVMF_CODE.fd"
FIRMWARE_VARS = ROOT / "tools/firmware/AAVMF_VARS.fd"

# Persistent data disk handed to the guest as the *second* virtio-blk device
# (the ESP is the first one).  Never reformat an existing image.
DISK_SIZE_BYTES = 32 * 1024 * 1024
DISK_LABEL = "RKOSDATA"

# Desktop health markers in the serial log.
HEALTH_SUCCESS = ("de: first frame", "de: compositor")
HEALTH_ERRORS = (
    "no program could be started",
    "package missing",
    "exec /system/start failed",
    "kernel segment is outside",
    "de: panic",
    "OUT OF MEMORY",
)

ANSI_RE = re.compile(r"\x1b\[[0-9;?=]*[ -/]*[@-~]")
CTRL_RE = re.compile(r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]")


class VMError(RuntimeError):
    """A user-visible VM startup/stop error."""


def _env_int(name: str, default: int) -> int:
    raw = os.environ.get(name)
    if raw is None or raw.strip() == "":
        return int(default)
    try:
        return int(raw)
    except ValueError as exc:
        raise VMError(f"{name} ist keine Zahl: {raw!r}") from exc


def _env_path(name: str, default: pathlib.Path) -> pathlib.Path:
    raw = os.environ.get(name)
    if raw:
        return pathlib.Path(raw).expanduser()
    return pathlib.Path(default)


def _pid_alive(pid: int) -> bool:
    if not pid or pid <= 0:
        return False
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    except OSError:
        return False


def _pid_cmdline(pid: int) -> str:
    try:
        return pathlib.Path(f"/proc/{pid}/cmdline").read_bytes().replace(b"\0", b" ").decode(
            "utf-8", "replace"
        )
    except Exception:
        return ""


def _port_open(port: int, host: str = "127.0.0.1", timeout: float = 0.2) -> bool:
    try:
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
            sock.settimeout(timeout)
            return sock.connect_ex((host, int(port))) == 0
    except OSError:
        return False


def _port_free(port: int) -> bool:
    try:
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            sock.bind(("0.0.0.0", int(port)))
        return True
    except OSError:
        return False


def _unix_socket_listening(path: pathlib.Path) -> bool:
    if not path.exists():
        return False
    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
            sock.settimeout(0.2)
            sock.connect(str(path))
        return True
    except OSError:
        return False


def _tail_lines(path: pathlib.Path, lines: int = 20, max_bytes: int = 262144) -> list[str]:
    """Last non-empty lines, with ANSI/terminal control sequences removed."""
    try:
        with open(path, "rb") as fh:
            fh.seek(0, os.SEEK_END)
            size = fh.tell()
            fh.seek(max(0, size - max_bytes))
            data = fh.read().decode("utf-8", "replace")
    except Exception:
        return []
    out: list[str] = []
    for raw in data.splitlines():
        text = ANSI_RE.sub("", raw).replace("\r", "")
        text = CTRL_RE.sub("", text).rstrip()
        if text:
            out.append(text)
    return out[-lines:]


def _ppm_to_png(data: bytes) -> bytes | None:
    """Convert a binary P6 PPM (QEMU screendump) to PNG, stdlib only."""
    if not data.startswith(b"P6"):
        return None
    idx, fields = 2, []
    try:
        while len(fields) < 3:
            while idx < len(data) and data[idx:idx + 1].isspace():
                idx += 1
            if data[idx:idx + 1] == b"#":
                while data[idx:idx + 1] not in (b"\n", b""):
                    idx += 1
                continue
            start = idx
            while idx < len(data) and not data[idx:idx + 1].isspace():
                idx += 1
            fields.append(int(data[start:idx]))
        idx += 1
        width, height, _ = fields
        if width <= 0 or height <= 0 or width * height > 64_000_000:
            return None
        pixels = data[idx:idx + width * height * 3]
        if len(pixels) < width * height * 3:
            return None
    except Exception:
        return None

    raw = bytearray()
    stride = width * 3
    for y in range(height):
        raw.append(0)  # PNG filter: none
        raw += pixels[y * stride:(y + 1) * stride]

    def chunk(kind: bytes, body: bytes) -> bytes:
        payload = kind + body
        return struct.pack(">I", len(body)) + payload + struct.pack(
            ">I", zlib.crc32(payload) & 0xFFFFFFFF
        )

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(bytes(raw), 6))
        + chunk(b"IEND", b"")
    )


class VMManager:
    """Start/stop one QEMU and report its state as plain JSON-able data."""

    def __init__(self, dash_port: int | None = None):
        self.dash_port = int(
            dash_port if dash_port is not None else os.environ.get("RKOS_DASH_PORT", "8787")
        )
        self._lock = threading.RLock()
        self._proc: subprocess.Popen | None = None
        self._pid: int | None = None
        self._started_at: float | None = None
        self._ready = False
        self._error: str | None = None
        self._warning: str | None = None
        self._shutdown = False
        self._autostart_thread: threading.Thread | None = None
        self.config_error: str | None = None
        self.ports_consistent = True

        ws_env = os.environ.get("RKOS_VM_WS_PORT")
        vnc_env = os.environ.get("RKOS_VM_VNC_PORT")
        self.ram_mib = _env_int("RKOS_VM_RAM", 4096)
        try:
            if vnc_env:
                self.rfb_port = _env_int("RKOS_VM_VNC_PORT", 5901)
            elif ws_env:
                self.rfb_port = _env_int("RKOS_VM_WS_PORT", 5701) + 200
            else:
                self.rfb_port = 5901
            self.ws_port = _env_int("RKOS_VM_WS_PORT", self.rfb_port - 200)
        except VMError as exc:
            self.rfb_port = 5901
            self.ws_port = 5701
            self.config_error = str(exc)

        self.display = self.rfb_port - 5900
        if self.config_error is None:
            if not (5900 <= self.rfb_port <= 5999):
                self.config_error = (
                    f"RKOS_VM_VNC_PORT muss zwischen 5900 und 5999 liegen (ist {self.rfb_port})"
                )
            elif self.ws_port != self.rfb_port - 200:
                self.config_error = (
                    "Ports passen nicht: QEMU leitet den WebSocket-Port aus dem "
                    f"VNC-Display ab (ws = vnc - 200). vnc={self.rfb_port} "
                    f"verlangt ws={self.rfb_port - 200}, gesetzt ist ws={self.ws_port}."
                )
            elif not (1 <= self.ws_port <= 65535):
                self.config_error = f"RKOS_VM_WS_PORT ist ungueltig: {self.ws_port}"
        self.ports_consistent = self.config_error is None

        # Keep the live instance (8787) on the canonical paths; a second
        # dashboard (tests, preview) gets its own files so it cannot clobber
        # the live VM/monitor/screenshot.
        suffix = "" if self.dash_port == 8787 else f"-{self.dash_port}"
        self.esp_path = _env_path("RKOS_VM_ESP", BUILD / "esp.img")
        self.esp_copy = _env_path("RKOS_VM_ESP_COPY", BUILD / f"esp-browser{suffix}.img")
        self.vars_copy = _env_path("RKOS_VM_VARS_COPY", BUILD / f"vars-browser{suffix}.fd")
        self.monitor_path = _env_path("RKOS_VM_MONITOR", BUILD / f"monitor{suffix}.sock")
        self.serial_path = _env_path("RKOS_VM_SERIAL", LIVE / f"serial{suffix}.log")
        self.log_path = _env_path("RKOS_VM_LOG", LIVE / f"vm{suffix}.log")
        self.pid_path = _env_path("RKOS_VM_PID", LIVE / "run" / f"vm-browser{suffix}.pid")
        self.screen_path = _env_path("RKOS_VM_SCREEN", LIVE / f"screen{suffix}.png")
        self.ppm_path = self.screen_path.with_suffix(".ppm")
        self.disk_path = _env_path("RKOS_VM_DISK", BUILD / f"disk{suffix}.img")
        self._disk_created = False
        self.health_timeout = _env_int("RKOS_VM_HEALTH_TIMEOUT", 25)

        self._screen_lock = threading.Lock()
        self._screen_thread = threading.Thread(
            target=self._screen_loop, name="rkos-vm-screen", daemon=True
        )
        self._screen_thread.start()

    # -- lifecycle ---------------------------------------------------------

    def start_async(self) -> None:
        """Kick off the initial boot without delaying the HTTP listener."""
        with self._lock:
            if self._shutdown:
                return
            if self._autostart_thread and self._autostart_thread.is_alive():
                return
            if self._pid and _pid_alive(self._pid):
                return
            self._autostart_thread = threading.Thread(
                target=self.start, name="rkos-vm-autostart", daemon=True
            )
            self._autostart_thread.start()

    def start(self) -> dict:
        with self._lock:
            ok = False
            try:
                self._start_locked()
                ok = True
            except Exception as exc:  # never let the dashboard die
                self._error = str(exc) or exc.__class__.__name__
                self._ready = False
            status = self.status()
            status["ok"] = ok
            return status

    def _start_locked(self) -> None:
        if self._shutdown:
            raise VMError("Server wird beendet")
        self._adopt_pidfile()
        if self._pid and _pid_alive(self._pid):
            self._ready = _port_open(self.ws_port) and _port_open(self.rfb_port)
            return
        self._pid = None
        self._proc = None
        self._started_at = None
        self._ready = False
        self._error = None
        self._warning = None

        if self.config_error:
            raise VMError(self.config_error)
        if not QEMU.exists():
            raise VMError(f"QEMU fehlt: {QEMU}")
        if not FIRMWARE_CODE.exists():
            raise VMError(f"Firmware fehlt: {FIRMWARE_CODE}")

        for name, port in (("VNC", self.rfb_port), ("WebSocket", self.ws_port)):
            if _port_open(port) or not _port_free(port):
                raise VMError(f"{name}-Port {port} ist bereits belegt")

        self._prepare_images()
        self._disk_created = False
        self._prepare_disk()
        self._clear_monitor()
        self.serial_path.parent.mkdir(parents=True, exist_ok=True)
        try:
            self.serial_path.write_bytes(b"")
        except Exception:
            pass
        self.screen_path.parent.mkdir(parents=True, exist_ok=True)
        for stale in (self.screen_path, self.ppm_path):
            try:
                stale.unlink()
            except FileNotFoundError:
                pass
            except Exception:
                pass

        args = [
            str(QEMU),
            "-M", "virt",
            "-cpu", "cortex-a57",
            "-smp", "2",
            "-m", str(self.ram_mib),
            "-drive", f"if=pflash,format=raw,unit=0,file={FIRMWARE_CODE},readonly=on",
            "-drive", f"if=pflash,format=raw,unit=1,file={self.vars_copy}",
            # virtio-blk order matters for the guest: ESP first (id=esp),
            # persistent FAT32 data disk second (id=data).
            "-drive", f"format=raw,file={self.esp_copy},if=none,id=esp",
            "-device", "virtio-blk-device,drive=esp",
            "-drive", f"format=raw,file={self.disk_path},if=none,id=data",
            "-device", "virtio-blk-device,drive=data",
            # Needed so keys from the browser actually reach the guest console.
            "-device", "virtio-keyboard-device",
            "-device", "virtio-tablet-device",
            # ArmVirtQemu uses ramfb for the UEFI graphical console; without it
            # VNC would show a black surface and the rkos terminal would only
            # be visible on the serial log.
            "-device", "ramfb",
            "-display", f"vnc=0.0.0.0:{self.display},websocket=on",
            "-monitor", f"unix:{self.monitor_path},server,nowait",
            "-serial", f"file:{self.serial_path}",
        ]
        self.log_path.parent.mkdir(parents=True, exist_ok=True)
        with open(self.log_path, "ab", buffering=0) as log:
            try:
                proc = subprocess.Popen(
                    args,
                    cwd=str(ROOT),
                    stdin=subprocess.DEVNULL,
                    stdout=log,
                    stderr=subprocess.STDOUT,
                    start_new_session=True,
                    close_fds=True,
                )
            except Exception as exc:
                raise VMError(f"QEMU konnte nicht gestartet werden: {exc}") from exc

        self._proc = proc
        self._pid = proc.pid
        self._started_at = time.time()
        self._write_pidfile(proc.pid)

        ready = self._wait_ready(proc, timeout=10.0)
        if proc.poll() is not None:
            tail = _tail_lines(self.log_path, 8)
            self._forget_process()
            detail = (" | ".join(tail[-4:]) if tail else "kein QEMU-Log")
            raise VMError(f"QEMU ist sofort beendet (Code {proc.returncode}): {detail}")
        self._ready = ready
        if not ready:
            self._warning = (
                "QEMU laeuft, aber VNC/WebSocket-Ports sind noch nicht erreichbar "
                "(Boot kann bei aarch64 ohne KVM einige Sekunden dauern)"
            )

    def stop(self) -> dict:
        with self._lock:
            ok = False
            try:
                self._stop_locked()
                ok = True
            except Exception as exc:
                self._error = f"Stop fehlgeschlagen: {exc}"
            status = self.status()
            status["ok"] = ok
            return status

    def _stop_locked(self) -> None:
        self._adopt_pidfile()
        pid = self._pid
        if pid and _pid_alive(pid):
            self._terminate(pid)
        self._forget_process()
        self._ready = False
        self._started_at = None
        if self.monitor_path.exists() and not _unix_socket_listening(self.monitor_path):
            try:
                self.monitor_path.unlink()
            except Exception:
                pass

    def _terminate(self, pid: int) -> None:
        """SIGTERM the QEMU process group, then SIGKILL if it lingers."""
        cmdline = _pid_cmdline(pid)
        if cmdline and "qemu-system-aarch64" not in cmdline:
            return
        try:
            os.killpg(pid, signal.SIGTERM)
        except ProcessLookupError:
            return
        except Exception:
            try:
                os.kill(pid, signal.SIGTERM)
            except Exception:
                return
        deadline = time.time() + 6.0
        while time.time() < deadline:
            if self._proc is not None:
                try:
                    self._proc.wait(timeout=0.15)
                    return
                except subprocess.TimeoutExpired:
                    pass
            if not _pid_alive(pid):
                break
            time.sleep(0.05)
        if _pid_alive(pid):
            try:
                os.killpg(pid, signal.SIGKILL)
            except Exception:
                try:
                    os.kill(pid, signal.SIGKILL)
                except Exception:
                    pass
            deadline = time.time() + 3.0
            while time.time() < deadline and _pid_alive(pid):
                if self._proc is not None:
                    try:
                        self._proc.wait(timeout=0.15)
                        return
                    except subprocess.TimeoutExpired:
                        pass
                time.sleep(0.05)
        if self._proc is not None:
            try:
                self._proc.wait(timeout=1.0)
            except Exception:
                pass

    def restart(self) -> dict:
        with self._lock:
            try:
                self._stop_locked()
            except Exception as exc:
                self._warning = f"Stopp vor Neustart: {exc}"
            time.sleep(0.25)
            ok = False
            try:
                self._start_locked()
                ok = True
            except Exception as exc:
                self._error = str(exc) or exc.__class__.__name__
                self._ready = False
            status = self.status()
            status["ok"] = ok
            return status

    def shutdown(self) -> None:
        with self._lock:
            if self._shutdown:
                return
            self._shutdown = True
            try:
                self._stop_locked()
            except Exception:
                pass

    # -- health -----------------------------------------------------------

    def health(self) -> dict:
        """Report whether the userland desktop actually came up.

        ``stage`` is one of stopped/booting/desktop/failed/timeout.  The UI only
        shows the red banner for failed/timeout; booting is not an error yet.
        """
        with self._lock:
            self._adopt_pidfile()
            running = bool(self._pid and _pid_alive(self._pid))
            lines = _tail_lines(self.serial_path, 200)
            last = lines[-5:]
            if self._error:
                return {"ok": False, "stage": "failed", "reason": self._error, "last_lines": last}
            if not running:
                return {"ok": False, "stage": "stopped", "reason": "VM ist gestoppt", "last_lines": last}
            for line in lines:
                for marker in HEALTH_ERRORS:
                    if marker in line:
                        return {"ok": False, "stage": "failed", "reason": line.strip(), "last_lines": last}
            if any(marker in line for line in lines for marker in HEALTH_SUCCESS):
                return {"ok": True, "stage": "desktop", "reason": "Desktop läuft", "last_lines": last}
            elapsed = None
            if self._started_at:
                elapsed = max(0.0, time.time() - self._started_at)
            else:
                try:
                    elapsed = max(0.0, time.time() - self.serial_path.stat().st_mtime)
                except Exception:
                    elapsed = 0.0
            if elapsed is None or elapsed < self.health_timeout:
                return {"ok": False, "stage": "booting", "reason": "Desktop startet noch", "last_lines": last}
            return {
                "ok": False,
                "stage": "timeout",
                "reason": f"kein 'de: first frame'/'de: compositor' nach {self.health_timeout} s",
                "last_lines": last,
            }

    # -- status ------------------------------------------------------------

    def status(self) -> dict:
        with self._lock:
            self._adopt_pidfile()
            pid = self._pid if self._pid and _pid_alive(self._pid) else None
            if pid is None:
                if self._pid is not None:
                    self._forget_process()
                self._ready = False
                self._started_at = None
            running = pid is not None
            if running and not self._ready:
                # QEMU may have been slow to open its ports after start().
                self._ready = _port_open(self.ws_port) and _port_open(self.rfb_port)
            uptime = None
            if running and self._started_at:
                uptime = int(max(0, time.time() - self._started_at))
            return {
                "running": running,
                "ws_port": self.ws_port,
                "rfb_port": self.rfb_port,
                "pid": pid,
                "uptime_s": uptime,
                "serial_tail": _tail_lines(self.serial_path, 20),
                "ready": bool(running and self._ready),
                "vnc_display": self.display if self.display >= 0 else None,
                "dash_port": self.dash_port,
                "serial_file": str(self.serial_path),
                "monitor_file": str(self.monitor_path),
                "esp": str(self.esp_copy),
                "disk": self._disk_info(),
                "ws_path": "/",
                "error": self._error,
                "warning": self._warning,
                "log_tail": _tail_lines(self.log_path, 12),
            }

    # -- pid file / adoption ----------------------------------------------

    def _read_pidfile(self) -> int | None:
        try:
            raw = self.pid_path.read_text().strip().split()
            return int(raw[0]) if raw else None
        except Exception:
            return None

    def _write_pidfile(self, pid: int) -> None:
        try:
            self.pid_path.parent.mkdir(parents=True, exist_ok=True)
            self.pid_path.write_text(f"{pid}\n")
        except Exception:
            pass

    def _adopt_pidfile(self) -> None:
        if self._pid and _pid_alive(self._pid):
            return
        pid = self._read_pidfile()
        if pid and _pid_alive(pid) and "qemu-system-aarch64" in _pid_cmdline(pid):
            self._pid = pid
            self._proc = None
            try:
                self._started_at = self.pid_path.stat().st_mtime
            except Exception:
                self._started_at = time.time()
            self._ready = _port_open(self.ws_port) and _port_open(self.rfb_port)
            return
        if self.pid_path.exists():
            try:
                self.pid_path.unlink()
            except Exception:
                pass

    def _forget_process(self) -> None:
        self._pid = None
        self._proc = None
        self._started_at = None
        try:
            self.pid_path.unlink()
        except FileNotFoundError:
            pass
        except Exception:
            pass

    # -- images / ports ----------------------------------------------------

    def _disk_info(self) -> dict:
        present = False
        size = 0
        try:
            size = self.disk_path.stat().st_size
            present = size > 0
        except Exception:
            pass
        try:
            rel = str(self.disk_path.resolve().relative_to(ROOT.resolve()))
        except Exception:
            rel = str(self.disk_path)
        return {
            "path": rel,
            "size_bytes": size,
            "present": present,
            "label": DISK_LABEL,
            "fstype": "FAT32",
            "expected_size_bytes": DISK_SIZE_BYTES,
            "created": self._disk_created,
        }

    def _prepare_disk(self) -> None:
        """Create the persistent 32 MiB FAT32 image on first use.

        An existing image is never reformatted: that would silently destroy the
        guest's data on every restart.  Only a missing or zero-length file is
        created.  A wrong-sized image is used as-is with a warning.
        """
        path = self.disk_path
        path.parent.mkdir(parents=True, exist_ok=True)
        if path.exists():
            try:
                size = path.stat().st_size
            except Exception:
                size = 0
            if size > 0:
                if size != DISK_SIZE_BYTES:
                    self._warning = (
                        f"Datenplatte {path.name} hat {size} Bytes statt "
                        f"{DISK_SIZE_BYTES}; wird unveraendert benutzt"
                    )
                return
            try:
                path.unlink()
            except Exception as exc:
                raise VMError(f"Leere Datenplatte kann nicht ersetzt werden: {exc}") from exc

        mkfs = shutil.which("mkfs.vfat") or shutil.which("mkfs.fat")
        if not mkfs:
            raise VMError("mkfs.vfat fehlt (dosfstools installieren)")
        tmp = path.with_name(path.name + ".tmp")
        try:
            with open(tmp, "wb") as fh:
                fh.truncate(DISK_SIZE_BYTES)
            proc = subprocess.run(
                [mkfs, "-F32", "-n", DISK_LABEL, str(tmp)],
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                timeout=30,
            )
            if proc.returncode != 0:
                detail = (proc.stderr or proc.stdout or "mkfs.vfat fehlgeschlagen").strip()
                raise VMError(f"FAT32-Formatierung fehlgeschlagen: {detail}")
            os.replace(tmp, path)
            self._disk_created = True
        except Exception as exc:
            try:
                tmp.unlink()
            except Exception:
                pass
            if isinstance(exc, VMError):
                raise
            raise VMError(f"Datenplatte {path} konnte nicht angelegt werden: {exc}") from exc

    def _prepare_images(self) -> None:
        if not self.esp_path.exists():
            raise VMError(
                f"ESP-Image fehlt: {self.esp_path} (erst scripts/build-esp.sh ausfuehren)"
            )
        if not FIRMWARE_VARS.exists():
            raise VMError(f"Firmware-VARS fehlt: {FIRMWARE_VARS}")
        self.esp_copy.parent.mkdir(parents=True, exist_ok=True)
        # Always refresh the browser copy.  Comparing size/mtime is not enough
        # when two test images have the same size (e.g. good vs. broken ESP).
        stale = True
        if stale:
            tmp = self.esp_copy.with_name(self.esp_copy.name + ".tmp")
            try:
                shutil.copyfile(self.esp_path, tmp)
                os.replace(tmp, self.esp_copy)
            except Exception as exc:
                try:
                    tmp.unlink()
                except Exception:
                    pass
                if self.esp_copy.exists() and self.esp_copy.stat().st_size > 0:
                    self._warning = (
                        f"ESP-Kopie konnte nicht aktualisiert werden ({exc}); "
                        "vorhandene Kopie wird benutzt"
                    )
                else:
                    raise VMError(f"ESP-Kopie fehlgeschlagen: {exc}") from exc
        tmp_vars = self.vars_copy.with_name(self.vars_copy.name + ".tmp")
        try:
            shutil.copyfile(FIRMWARE_VARS, tmp_vars)
            os.replace(tmp_vars, self.vars_copy)
        except Exception as exc:
            try:
                tmp_vars.unlink()
            except Exception:
                pass
            raise VMError(f"VARS-Kopie fehlgeschlagen: {exc}") from exc
        try:
            self.serial_path.parent.mkdir(parents=True, exist_ok=True)
            # Do not truncate a live log: QEMU opens it with O_TRUNC for "file:".
        except Exception:
            pass

    def _clear_monitor(self) -> None:
        self.monitor_path.parent.mkdir(parents=True, exist_ok=True)
        if not self.monitor_path.exists():
            return
        if _unix_socket_listening(self.monitor_path):
            raise VMError(f"Monitor-Socket ist bereits belegt: {self.monitor_path}")
        try:
            self.monitor_path.unlink()
        except Exception as exc:
            raise VMError(f"Monitor-Socket kann nicht entfernt werden: {exc}") from exc

    def _wait_ready(self, proc: subprocess.Popen, timeout: float) -> bool:
        deadline = time.time() + timeout
        while time.time() < deadline:
            if proc.poll() is not None:
                return False
            if _port_open(self.ws_port) and _port_open(self.rfb_port):
                time.sleep(0.1)
                return True
            time.sleep(0.15)
        return False

    # -- screenshots -------------------------------------------------------

    def _screen_loop(self) -> None:
        while True:
            try:
                with self._lock:
                    alive = bool(self._pid and _pid_alive(self._pid) and self._ready)
                if alive:
                    self._screendump()
            except Exception:
                pass
            time.sleep(2.5)

    def _screendump(self) -> None:
        if not _unix_socket_listening(self.monitor_path):
            return
        with self._screen_lock:
            try:
                self.ppm_path.unlink()
            except FileNotFoundError:
                pass
            except Exception:
                pass
            try:
                with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
                    sock.settimeout(2.0)
                    sock.connect(str(self.monitor_path))
                    sock.sendall(f"screendump {self.ppm_path}\n".encode())
                    time.sleep(0.12)
                    try:
                        sock.recv(65536)
                    except Exception:
                        pass
            except Exception:
                return
            deadline = time.time() + 2.0
            while time.time() < deadline and not self.ppm_path.exists():
                time.sleep(0.05)
            try:
                data = self.ppm_path.read_bytes()
            except Exception:
                return
            png = _ppm_to_png(data)
            if png:
                tmp = self.screen_path.with_name(self.screen_path.name + ".tmp")
                try:
                    tmp.write_bytes(png)
                    os.replace(tmp, self.screen_path)
                except Exception:
                    try:
                        tmp.unlink()
                    except Exception:
                        pass
            try:
                self.ppm_path.unlink()
            except Exception:
                pass


if __name__ == "__main__":
    # Tiny manual test: start, print status, wait, stop.
    vm = VMManager()
    print(vm.start())
    try:
        for _ in range(30):
            time.sleep(1)
            st = vm.status()
            if st["ready"]:
                break
        print(vm.status())
    finally:
        print(vm.stop())
