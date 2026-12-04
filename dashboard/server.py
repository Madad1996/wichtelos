#!/usr/bin/env python3
"""rkos live dashboard: tiny SSE + static server + browser VM supervisor.

Endpoints:
  GET  /                 -> dashboard UI
  GET  /events           -> text/event-stream (state snapshots)
  GET  /screen.png       -> latest QEMU screenshot (fallback for noVNC)
  GET  /api/state        -> JSON snapshot
  POST /api/set?k=v      -> update state (used by build tooling)
  GET  /vm               -> noVNC emulator page
  GET  /novnc/...        -> vendored noVNC static files
  GET  /docs/...         -> project docs (read-only, for matrix links)
  GET  /download/<name>  -> allowlisted release artifacts from dist/
  GET  /api/vm           -> VM status JSON
  GET  /api/tests        -> component matrix JSON from .live/tests.json
  POST /api/vm/start     -> start QEMU if it is not running
  POST /api/vm/restart   -> stop + start QEMU
  POST /api/vm/stop      -> stop QEMU

Everything is stdlib-only.  The server deliberately catches errors around the
VM so a locked image or a taken port can never take the dashboard down.
"""
import atexit
import json
import mimetypes
import os
import pathlib
import signal
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, unquote, urlparse

ROOT = pathlib.Path(__file__).resolve().parent.parent
LIVE = ROOT / ".live"
STATE = LIVE / "state.json"
ACTIVITY = LIVE / "activity.log"
SCREEN = LIVE / "screen.png"
TESTS = pathlib.Path(os.environ.get("RKOS_TESTS_FILE") or (LIVE / "tests.json"))
DIST = pathlib.Path(os.environ.get("RKOS_DIST_DIR") or (ROOT / "dist"))
STATIC = ROOT / "dashboard/static"
NOVNC = STATIC / "novnc"
ASSETS = STATIC / "assets"
PORT = int(os.environ.get("RKOS_DASH_PORT", "8787"))

# Explicit download allowlist: no user-controlled path components, no dirs.
DOWNLOAD_ALLOWLIST = {
    "rkos-esp.img": ("rkos-esp.img", "application/octet-stream"),
    "rkos-esp.img.sha256": ("rkos-esp.img.sha256", "text/plain; charset=utf-8"),
    "MANIFEST.txt": ("MANIFEST.txt", "text/plain; charset=utf-8"),
    "README-UTM.md": ("README-UTM.md", "text/markdown; charset=utf-8"),
    "rkos-qemu-mac.zip": ("rkos-qemu-mac.zip", "application/zip"),
    "rkos.utm.zip": ("rkos.utm.zip", "application/zip"),
    "UTM-MANIFEST.txt": ("UTM-MANIFEST.txt", "text/plain; charset=utf-8"),
}

try:  # works both as `python3 dashboard/server.py` and as a module
    from rfb import type_into as rfb_type_into
    from vm import VMManager
except Exception:  # pragma: no cover - fallback for package imports/tests
    from dashboard.rfb import type_into as rfb_type_into
    from dashboard.vm import VMManager

DEFAULTS = {
    "phase": "Planung",
    "step": "Umgebung wird eingerichtet",
    "status": "running",       # running | done | blocked | failed
    "progress": 5,
    "tasks": [],
    "artifacts": [],
}

# Explicit table: some noVNC assets (modules, fonts, svg) confuse system mime
# databases, and a wrong Content-Type makes ES modules fail in the browser.
MIME = {
    ".html": "text/html; charset=utf-8",
    ".htm": "text/html; charset=utf-8",
    ".js": "text/javascript; charset=utf-8",
    ".mjs": "text/javascript; charset=utf-8",
    ".css": "text/css; charset=utf-8",
    ".json": "application/json; charset=utf-8",
    ".svg": "image/svg+xml",
    ".png": "image/png",
    ".jpg": "image/jpeg",
    ".jpeg": "image/jpeg",
    ".gif": "image/gif",
    ".ico": "image/x-icon",
    ".cur": "image/x-icon",
    ".woff": "font/woff",
    ".woff2": "font/woff2",
    ".ttf": "font/ttf",
    ".otf": "font/otf",
    ".wasm": "application/wasm",
    ".map": "application/json; charset=utf-8",
    ".txt": "text/plain; charset=utf-8",
    ".md": "text/plain; charset=utf-8",
}

VM = None  # set in main(); handlers tolerate None

# Display-only aliases.  The technical session name is the address for
# send_message; the dashboard shows the alias and keeps the technical name in
# `agent_id` (used as the tooltip).
AGENT_ALIASES = {
    "kernel-core": "Vulcan",
    "fbconsole": "Helios",
    "de-wm": "Wright",
    "de-apps": "Daedalus",
    "de-cursor": "Arrow",
    "de-flicker": "Prism",
    "gfx-core": "Mosaic",
    "web-emu": "Portal",
    "apps-as-binaries": "Hermes",
    "vfs": "Archive",
    "proc": "Conductor",
    "syscalls": "Gatekeeper",
    "usermode": "Frontier",
    "busybox-harness": "Pilot",
    "term-core": "Scribe",
    "shell-cmd": "Bashful",
    "uefi-boot": "Boots",
    "mouse-driver": "Compass",
    # Combined session used by the current persistence task.
    "vfs/fbconsole": "Archive + Helios",
}

# Agents whose workstream is finished.  They stay addressable (technical name),
# but the dashboard hides them unless "Auch retired anzeigen" is checked.
RETIRED_AGENTS = {
    "uefi-boot", "gfx-core", "fbconsole", "mouse-driver", "de-cursor",
    "de-flicker", "shell-cmd", "busybox-harness", "apps-as-binaries",
    "proc", "syscalls", "vfs", "vfs/fbconsole",
}
ACTIVE_AGENTS = [
    "kernel-core", "de-wm", "de-apps", "term-core", "usermode", "web-emu",
]
AGENT_ROSTER_ORDER = ACTIVE_AGENTS + [
    "uefi-boot", "gfx-core", "fbconsole", "mouse-driver", "de-cursor",
    "de-flicker", "shell-cmd", "busybox-harness", "apps-as-binaries",
    "proc", "syscalls", "vfs", "vfs/fbconsole",
]

# Canonical component/test matrix.  .live/tests.json may use any structure;
# keys are normalised (rkos-gfx, crates/rkos-gfx, gfx, ...) to these ids.
COMPONENT_DEFS = [
    ("kernel", "Kernel", "kernel"),
    ("terminal", "terminal", "crates"),
    ("gfx", "gfx", "crates"),
    ("de", "de", "crates"),
    ("compositor", "compositor", "crates"),
    ("linux-abi", "linux-abi", "crates"),
    ("syscalls", "syscalls", "crates"),
    ("vfs", "vfs", "crates"),
    ("proc", "proc", "crates"),
    ("apps/terminal", "apps/terminal", "apps"),
    ("apps/sysinfo", "apps/sysinfo", "apps"),
    ("apps/files", "apps/files", "apps"),
    ("apps/rt", "apps/rt", "apps"),
    ("modloader", "modloader", "crates"),
    ("initramfs", "System-Paket", "crates"),
]
COMPONENT_IDS = {cid for cid, _, _ in COMPONENT_DEFS}
COMPONENT_DOCS = {
    "linux-abi": "/docs/LINUX-ABI.md",
}

STATUS_PASS = {"pass", "passed", "ok", "okay", "green", "done", "success", "succeeded", "gruen", "grün", "true", "1"}
STATUS_FAIL = {"fail", "failed", "error", "red", "broken", "false", "0"}
STATUS_RUN = {"running", "run", "wip", "active", "partial", "yellow", "in-progress", "progress"}
STATUS_PENDING = {"pending", "todo", "queued", "open", "skip", "skipped", "waiting", "grey", "gray", "planned"}
STATUS_WARN = {"warn", "warning", "manual", "manual-required", "attention"}
TEST_NOTES = {
    "qemu/utm": "UTM-Import bestaetigt; Bundle mit virtio-ramfb",
    "qemu/sound": "virtio-sound-device im QEMU-Paket; UTM-Argument fuer Spice in README",
}

TEST_ALIASES = {
    "desktop": "de",
    "wm": "de",
    "window-manager": "de",
    "windowmanager": "de",
    "linuxabi": "linux-abi",
    "linuxabi-syscalls": "linux-abi",
    "app-terminal": "apps/terminal",
    "terminal-app": "apps/terminal",
    "app-sysinfo": "apps/sysinfo",
    "sysinfo-app": "apps/sysinfo",
    "app-files": "apps/files",
    "files-app": "apps/files",
    "app-rt": "apps/rt",
    "rt-app": "apps/rt",
    "module-loader": "modloader",
    "modules": "modloader",
    "init-ramfs": "initramfs",
}


def _status_class(raw) -> str:
    if isinstance(raw, bool):
        return "pass" if raw else "fail"
    text = str(raw).strip().lower()
    if text in STATUS_PASS:
        return "pass"
    if text in STATUS_FAIL:
        return "fail"
    if text in STATUS_RUN:
        return "running"
    if text in STATUS_PENDING:
        return "pending"
    if text in STATUS_WARN:
        return "warn"
    return "unknown"


def _normalise_test_id(raw: str) -> str:
    key = str(raw).strip().lower().replace("_", "-").replace(" ", "-")
    key = key.replace(".elf", "")
    for prefix in ("crates/", "components/", "component/", "tests/", "test/"):
        if key.startswith(prefix):
            key = key[len(prefix):]
    if key.startswith("rkos-"):
        key = key[5:]
    if key.startswith("apps/") or key.startswith("apps-"):
        rest = key.split("/", 1)[1] if "/" in key else key[5:]
        rest = rest.removeprefix("rkos-").removeprefix("app-")
        if rest.endswith("-app"):
            rest = rest[:-4]
        return "apps/" + rest
    return TEST_ALIASES.get(key, key)


def _iter_test_statuses(obj, prefix=""):
    """Yield (dotted-or-slashed key, raw status) from loosely structured JSON."""
    if isinstance(obj, dict):
        explicit = obj.get("status", obj.get("state", obj.get("result")))
        if isinstance(explicit, (str, bool, int, float)):
            key = prefix.rstrip("/")
            if key:
                yield key, explicit
            return
        for key, value in obj.items():
            name = str(key)
            if name.lower() in ("updated", "generated", "version", "source", "note", "notes"):
                continue
            yield from _iter_test_statuses(value, f"{prefix}{name}/")
    elif isinstance(obj, list):
        for index, value in enumerate(obj):
            if isinstance(value, dict):
                name = (value.get("id") or value.get("name") or value.get("component")
                        or value.get("crate") or value.get("test") or index)
                explicit = value.get("status", value.get("state", value.get("result")))
                if isinstance(explicit, (str, bool, int, float)):
                    yield f"{prefix}{name}", explicit
                else:
                    yield from _iter_test_statuses(value, f"{prefix}{name}/")
            elif isinstance(value, str):
                yield f"{prefix}{index}", value
    else:
        key = prefix.rstrip("/")
        if key:
            yield key, obj


def _test_group(sid: str) -> str:
    if sid in COMPONENT_IDS:
        for cid, _, group in COMPONENT_DEFS:
            if cid == sid:
                return group
    if sid.startswith("apps/"):
        return "apps"
    if sid.startswith("qemu/") or sid.startswith("e2e/"):
        return "qemu"
    if "/" in sid:
        return "other"
    return "crates"


VERIFY_SUMMARY = ROOT / "build/verify/latest/summary.json"


def read_verify():
    """Read the verify-all badge from summary.json, falling back to tests.json.

    The badge is derived from ok/status/counts, never from the optional
    ``badge`` display helper.  Keep this stdlib-only and failure tolerant: a
    missing or half-written file must not break the dashboard.
    """
    data = None
    source = None
    try:
        data = json.loads(VERIFY_SUMMARY.read_text())
        source = "build/verify/latest/summary.json"
    except Exception:
        pass
    if data is None:
        try:
            tests = json.loads(TESTS_FILE.read_text())
            latest = tests.get("verify", {}).get("latest")
            if isinstance(latest, dict):
                data = latest
                source = ".live/tests.json#verify.latest"
        except Exception:
            pass
    if not isinstance(data, dict):
        return {
            "ok": False, "status": "FAIL", "mode": "unknown",
            "counts": {"total": 0, "pass": 0, "fail": 0, "skip": 0},
            "failed": [], "generated_at": None, "duration_seconds": None,
            "value": "—", "source": None,
        }
    counts = data.get("counts") if isinstance(data.get("counts"), dict) else {}
    total = int(counts.get("total", data.get("total", 0)) or 0)
    passed = int(counts.get("pass", data.get("pass", 0)) or 0)
    failed_n = int(counts.get("fail", data.get("fail", 0)) or 0)
    skip = int(counts.get("skip", data.get("skip", 0)) or 0)
    raw_status = str(data.get("status", "")).upper()
    if "ok" in data:
        ok = bool(data.get("ok"))
    else:
        ok = raw_status == "PASS" and failed_n == 0
    status = "PASS" if ok else "FAIL"
    failed = data.get("failed") if isinstance(data.get("failed"), list) else []
    return {
        "ok": ok,
        "status": status,
        "mode": data.get("mode", "unknown"),
        "counts": {"total": total, "pass": passed, "fail": failed_n, "skip": skip},
        "failed": failed,
        "generated_at": data.get("generated_at"),
        "duration_seconds": data.get("duration_seconds"),
        "value": f"{passed}/{total}",
        "source": source,
    }


def read_tests():
    """Read .live/tests.json and return a stable matrix for the UI.

    Missing or malformed files are not an error for the dashboard: every
    component simply reports "unknown".
    """
    parsed = None
    error = None
    mtime = None
    if not TESTS.exists():
        error = "keine .live/tests.json – Status unbekannt"
    else:
        try:
            parsed = json.loads(TESTS.read_text())
            mtime = TESTS.stat().st_mtime
        except Exception as exc:
            error = f"tests.json nicht lesbar: {exc}"
    found = {}
    extras = {}
    if parsed is not None:
        try:
            for raw_key, raw_status in _iter_test_statuses(parsed):
                sid = _normalise_test_id(raw_key)
                if not sid:
                    continue
                entry = (_status_class(raw_status), str(raw_status))
                if sid in COMPONENT_IDS:
                    found[sid] = entry
                else:
                    extras[sid] = entry
        except Exception as exc:
            error = f"tests.json nicht auswertbar: {exc}"
            parsed = None
            found = {}
            extras = {}
    items = []
    for cid, label, group in COMPONENT_DEFS:
        status, raw = found.get(cid, ("unknown", None))
        items.append({
            "id": cid,
            "label": label,
            "group": group,
            "status": status,
            "raw": raw,
            "doc": COMPONENT_DOCS.get(cid),
        })
    for sid in sorted(extras):
        status, raw = extras[sid]
        items.append({
            "id": sid,
            "label": sid.split("/", 1)[1] if sid.startswith(("qemu/", "e2e/")) else sid,
            "group": _test_group(sid),
            "status": status,
            "raw": raw,
            "note": TEST_NOTES.get(sid),
        })
    summary = {"pass": 0, "fail": 0, "running": 0, "pending": 0, "unknown": 0, "total": len(items)}
    for item in items:
        summary[item["status"]] = summary.get(item["status"], 0) + 1
    return {
        "available": parsed is not None and error is None,
        "source": str(TESTS),
        "error": error,
        "updated": mtime,
        "items": items,
        "summary": summary,
    }


def read_state():
    st = dict(DEFAULTS)
    try:
        st.update(json.loads(STATE.read_text()))
    except Exception:
        pass
    # Map technical session names to display aliases without touching the
    # on-disk state or losing the addressable name.
    tasks = []
    for task in st.get("tasks", []):
        item = dict(task)
        raw = item.get("agent")
        if raw:
            item["agent_id"] = raw
            item["agent"] = AGENT_ALIASES.get(raw, raw)
            item["agent_retired"] = raw in RETIRED_AGENTS
        tasks.append(item)
    st["tasks"] = tasks
    st["agents"] = [
        {
            "agent": agent,
            "alias": AGENT_ALIASES.get(agent, agent),
            "retired": agent in RETIRED_AGENTS,
        }
        for agent in AGENT_ROSTER_ORDER
    ]
    try:
        st["activity"] = ACTIVITY.read_text(errors="replace").splitlines()[-60:]
    except Exception:
        st["activity"] = []
    st["tests"] = read_tests()
    st["verify"] = read_verify()
    st["updated"] = time.time()
    return st


def write_state(patch):
    try:
        st = json.loads(STATE.read_text())
    except Exception:
        st = dict(DEFAULTS)
    st.update(patch)
    st["updated"] = time.time()
    STATE.parent.mkdir(parents=True, exist_ok=True)
    tmp = STATE.with_suffix(".tmp")
    tmp.write_text(json.dumps(st, indent=1))
    tmp.replace(STATE)


def _mime(path: pathlib.Path) -> str:
    return MIME.get(path.suffix.lower()) or mimetypes.guess_type(str(path))[0] or "application/octet-stream"


def _static_target(base: pathlib.Path, rel: str) -> pathlib.Path | None:
    """Resolve a URL path below base, rejecting traversal and NUL bytes."""
    rel = unquote(rel)
    if "\x00" in rel:
        return None
    rel = rel.lstrip("/")
    if not rel:
        rel = "vnc.html"
    try:
        target = (base / rel).resolve()
        base_r = base.resolve()
        if target != base_r and base_r not in target.parents:
            return None
        if target.is_dir():
            target = target / "index.html"
        if not target.is_file():
            return None
        return target
    except Exception:
        return None


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "rkos-dash/2.0"

    def log_message(self, *a):
        pass

    # -- helpers -----------------------------------------------------------

    def _send(self, code, ctype, body, extra=None, cache=None):
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", cache or "no-store")
        for k, v in (extra or {}).items():
            self.send_header(k, v)
        self.end_headers()
        try:
            self.wfile.write(body)
        except (BrokenPipeError, ConnectionResetError):
            pass

    def _json(self, code, obj, extra=None):
        try:
            body = json.dumps(obj, ensure_ascii=True).encode()
        except Exception as exc:
            body = json.dumps({"ok": False, "error": f"JSON-Fehler: {exc}"}).encode()
            code = 500
        self._send(code, "application/json", body, extra)

    def _file(self, path: pathlib.Path, ctype=None, cache=None):
        try:
            body = path.read_bytes()
        except Exception:
            self._send(404, "text/plain; charset=utf-8", b"not found")
            return
        self._send(200, ctype or _mime(path), body, cache=cache)

    def _asset_target(self, path: str):
        """Allowlisted logo assets only; no traversal, no arbitrary files."""
        rel = unquote(path[len("/assets/"):])
        if "\\" in rel or "\x00" in rel:
            return None
        name = rel[len("logo/"):] if rel.startswith("logo/") else rel
        if "/" in name or not name.startswith("rkos-logo") or not name.endswith(".png"):
            return None
        base = ASSETS.resolve()
        target = (ASSETS / rel).resolve()
        try:
            if base not in target.parents or not target.is_file():
                return None
        except Exception:
            return None
        return target

    def _drain(self):
        try:
            length = int(self.headers.get("Content-Length", "0") or "0")
        except Exception:
            length = 0
        if length > 0:
            try:
                self.rfile.read(min(length, 1024 * 1024))
            except Exception:
                pass

    def _vm(self):
        return VM

    def _download_entry(self, path: str):
        """Return (file, content-type) for an allowlisted download, else None."""
        name = unquote(path[len("/download/"):])
        if "/" in name or "\\" in name or name in ("", ".", ".."):
            return None
        entry = DOWNLOAD_ALLOWLIST.get(name)
        if entry is None:
            return None
        filename, ctype = entry
        target = (DIST / filename).resolve()
        try:
            if DIST.resolve() not in target.parents or not target.is_file():
                return None
        except Exception:
            return None
        return target, ctype

    def _send_download(self, target: pathlib.Path, ctype: str, head: bool = False):
        try:
            size = target.stat().st_size
        except Exception:
            self._send(404, "text/plain; charset=utf-8", b"not found")
            return
        start, end, code = 0, size - 1, 200
        range_header = self.headers.get("Range", "")
        if range_header.startswith("bytes=") and size > 0:
            spec = range_header[6:].split(",", 1)[0].strip()
            try:
                first, _, last = spec.partition("-")
                if first:
                    start = int(first)
                    end = int(last) if last else size - 1
                elif last:
                    # suffix range: last N bytes
                    length = int(last)
                    start = max(0, size - length)
                    end = size - 1
                else:
                    raise ValueError
                if start < 0 or start >= size or end < start:
                    raise ValueError
                end = min(end, size - 1)
                code = 206
            except Exception:
                self.send_response(416)
                self.send_header("Content-Range", f"bytes */{size}")
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
        length = (end - start + 1) if size > 0 else 0
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(length))
        self.send_header("Content-Disposition", f'attachment; filename="{target.name}"')
        self.send_header("Accept-Ranges", "bytes")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("X-Content-Type-Options", "nosniff")
        if code == 206:
            self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
        self.end_headers()
        if head:
            return
        try:
            with open(target, "rb") as fh:
                fh.seek(start)
                remaining = length
                while remaining > 0:
                    chunk = fh.read(min(256 * 1024, remaining))
                    if not chunk:
                        break
                    self.wfile.write(chunk)
                    remaining -= len(chunk)
        except (BrokenPipeError, ConnectionResetError):
            pass

    # -- HEAD --------------------------------------------------------------

    def do_HEAD(self):
        try:
            p = urlparse(self.path).path
            if p in ("/", "/index.html"):
                self._head_file(STATIC / "index.html")
            elif p in ("/vm", "/vm.html"):
                self._head_file(STATIC / "vm.html")
            elif p.startswith("/novnc/"):
                target = _static_target(NOVNC, p[len("/novnc/"):])
                if target is None:
                    self._send(404, "text/plain; charset=utf-8", b"")
                else:
                    self._head_file(target)
            elif p.startswith("/docs/"):
                target = _static_target(ROOT / "docs", p[len("/docs/"):])
                if target is None:
                    self._send(404, "text/plain; charset=utf-8", b"")
                else:
                    self._head_file(target)
            elif p.startswith("/download/"):
                entry = self._download_entry(p)
                if entry is None:
                    self._send(404, "text/plain; charset=utf-8", b"")
                else:
                    self._send_download(entry[0], entry[1], head=True)
            elif p.startswith("/assets/"):
                target = self._asset_target(p)
                if target is None:
                    self._send(404, "text/plain; charset=utf-8", b"")
                else:
                    self._head_file(target, ctype="image/png", cache="public, max-age=86400")
            elif p == "/favicon.ico":
                target = ASSETS / "rkos-logo-32.png"
                if target.is_file():
                    self._head_file(target, ctype="image/png", cache="public, max-age=86400")
                else:
                    self._send(204, "text/plain; charset=utf-8", b"")
            elif p == "/api/vm/health":
                vm = self._vm()
                if vm is None:
                    self._json(503, {"ok": False, "stage": "stopped", "reason": "VM-Supervisor fehlt", "last_lines": []})
                else:
                    self._json(200, vm.health())
            elif p == "/api/verify":
                self._json(200, read_verify())
            elif p in ("/screen.png", "/api/vm", "/api/state", "/api/tests"):
                # Small status resources: report presence without a body.
                self.send_response(200)
                self.send_header("Content-Type", "application/json" if p.startswith("/api/") else "image/png")
                self.send_header("Content-Length", "0")
                self.send_header("Cache-Control", "no-store")
                self.end_headers()
            else:
                self._send(404, "text/plain; charset=utf-8", b"")
        except Exception:
            try:
                self._send(500, "text/plain; charset=utf-8", b"")
            except Exception:
                pass

    def _head_file(self, path: pathlib.Path, ctype=None, cache=None):
        try:
            size = path.stat().st_size
        except Exception:
            self._send(404, "text/plain; charset=utf-8", b"")
            return
        self.send_response(200)
        self.send_header("Content-Type", ctype or _mime(path))
        self.send_header("Content-Length", str(size))
        self.send_header("Cache-Control", cache or "no-store")
        self.end_headers()

    # -- GET ---------------------------------------------------------------

    def do_GET(self):
        try:
            self._do_get()
        except (BrokenPipeError, ConnectionResetError):
            return
        except Exception as exc:
            try:
                self._send(500, "text/plain; charset=utf-8", f"server error: {exc}".encode())
            except Exception:
                pass

    def _do_get(self):
        parsed = urlparse(self.path)
        p = parsed.path
        if p in ("/", "/index.html"):
            self._file(STATIC / "index.html", "text/html; charset=utf-8")
        elif p == "/events":
            self._events()
        elif p == "/api/state":
            self._json(200, read_state())
        elif p == "/api/tests":
            self._json(200, read_tests())
        elif p == "/api/verify":
            self._json(200, read_verify())
        elif p == "/screen.png":
            self._screen()
        elif p in ("/vm", "/vm.html"):
            self._file(STATIC / "vm.html", "text/html; charset=utf-8")
        elif p == "/novnc":
            self._send(302, "text/plain; charset=utf-8", b"", {"Location": "/novnc/vnc.html"})
        elif p == "/novnc/":
            self._send(302, "text/plain; charset=utf-8", b"", {"Location": "/novnc/vnc.html"})
        elif p.startswith("/novnc/"):
            target = _static_target(NOVNC, p[len("/novnc/"):])
            if target is None:
                self._send(404, "text/plain; charset=utf-8", b"not found")
            else:
                self._file(target)
        elif p == "/docs":
            self._send(302, "text/plain; charset=utf-8", b"", {"Location": "/docs/README.md"})
        elif p == "/docs/":
            self._send(302, "text/plain; charset=utf-8", b"", {"Location": "/docs/README.md"})
        elif p.startswith("/docs/"):
            target = _static_target(ROOT / "docs", p[len("/docs/"):])
            if target is None:
                self._send(404, "text/plain; charset=utf-8", b"not found")
            else:
                self._file(target)
        elif p.startswith("/download/"):
            entry = self._download_entry(p)
            if entry is None:
                self._send(404, "text/plain; charset=utf-8", b"not found")
            else:
                self._send_download(entry[0], entry[1], head=False)
        elif p.startswith("/assets/"):
            target = self._asset_target(p)
            if target is None:
                self._send(404, "text/plain; charset=utf-8", b"not found")
            else:
                self._file(target, "image/png", cache="public, max-age=86400")
        elif p == "/api/vm/health":
            vm = self._vm()
            if vm is None:
                self._json(503, {"ok": False, "stage": "stopped", "reason": "VM-Supervisor fehlt", "last_lines": []})
            else:
                self._json(200, vm.health())
        elif p == "/api/vm":
            self._vm_status()
        elif p == "/favicon.ico":
            target = ASSETS / "rkos-logo-32.png"
            if target.is_file():
                self._file(target, "image/png", cache="public, max-age=86400")
            else:
                self._send(204, "text/plain; charset=utf-8", b"")
        elif p == "/healthz":
            self._json(200, {"ok": True, "pid": os.getpid()})
        else:
            self._send(404, "text/plain; charset=utf-8", b"not found")

    def _events(self):
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Connection", "keep-alive")
        self.end_headers()
        try:
            while True:
                self.wfile.write(b"data: " + json.dumps(read_state()).encode() + b"\n\n")
                self.wfile.flush()
                time.sleep(0.7)
        except Exception:
            return

    def _screen(self):
        vm = self._vm()
        candidates = []
        if vm is not None:
            candidates.append(vm.screen_path)
        candidates.append(SCREEN)
        seen = set()
        for path in candidates:
            key = str(path)
            if key in seen:
                continue
            seen.add(key)
            try:
                body = path.read_bytes()
            except Exception:
                continue
            if body:
                self._send(200, "image/png", body)
                return
        self._send(404, "text/plain; charset=utf-8", b"no screen yet")

    def _vm_status(self):
        vm = self._vm()
        if vm is None:
            self._json(
                503,
                {
                    "running": False,
                    "ws_port": int(os.environ.get("RKOS_VM_WS_PORT", "5701")),
                    "rfb_port": int(os.environ.get("RKOS_VM_VNC_PORT", "5901")),
                    "pid": None,
                    "uptime_s": None,
                    "serial_tail": [],
                    "disk": {
                        "path": "build/disk.img",
                        "size_bytes": 0,
                        "present": False,
                        "label": "RKOSDATA",
                        "fstype": "FAT32",
                    },
                    "error": "VM-Supervisor nicht initialisiert",
                },
            )
            return
        try:
            self._json(200, vm.status())
        except Exception as exc:
            self._json(500, {"running": False, "error": f"VM-Status fehlgeschlagen: {exc}"})

    # -- POST --------------------------------------------------------------

    def do_POST(self):
        try:
            self._do_post()
        except (BrokenPipeError, ConnectionResetError):
            return
        except Exception as exc:
            self._drain()
            try:
                self._json(500, {"ok": False, "error": f"server error: {exc}"})
            except Exception:
                pass

    def _do_post(self):
        parsed = urlparse(self.path)
        p = parsed.path
        if p == "/api/set":
            q = parse_qs(parsed.query)
            patch = {}
            for k, v in q.items():
                val = v[0]
                if k in ("progress",):
                    try:
                        val = int(float(val))
                    except Exception:
                        pass
                if k == "tasks" or k == "artifacts":
                    try:
                        val = json.loads(val)
                    except Exception:
                        pass
                patch[k] = val
            self._drain()
            write_state(patch)
            self._json(200, read_state())
        elif p == "/api/vm":
            # Friendly alias: POST /api/vm behaves like a status read.
            self._drain()
            self._vm_status()
        elif p == "/api/vm/start":
            self._drain()
            vm = self._vm()
            if vm is None:
                self._json(503, {"ok": False, "running": False, "error": "VM-Supervisor fehlt"})
                return
            st = vm.start() if not vm.status().get("running") else vm.status()
            self._json(200, st)
        elif p == "/api/vm/restart":
            self._drain()
            vm = self._vm()
            if vm is None:
                self._json(503, {"ok": False, "running": False, "error": "VM-Supervisor fehlt"})
                return
            st = vm.restart()
            self._json(200, st)
        elif p == "/api/vm/terminal":
            self._drain()
            vm = self._vm()
            if vm is None:
                self._json(503, {"ok": False, "running": False, "error": "VM-Supervisor fehlt"})
                return
            st = vm.restart()
            threading.Thread(target=_boot_menu_terminal, args=(vm,), daemon=True).start()
            st = dict(st)
            st["terminal_requested"] = True
            self._json(200, st)
        elif p == "/api/vm/stop":
            self._drain()
            vm = self._vm()
            if vm is None:
                self._json(503, {"ok": False, "running": False, "error": "VM-Supervisor fehlt"})
                return
            st = vm.stop()
            self._json(200, st)
        else:
            self._drain()
            self._send(404, "text/plain; charset=utf-8", b"not found")


def _boot_menu_terminal(vm):
    """Restart completed: wait for the UEFI boot menu, then press 't' via RFB."""
    deadline = time.time() + 120
    serial = vm.serial_path
    seen = False
    while time.time() < deadline:
        try:
            text = serial.read_text(errors="replace")
        except Exception:
            text = ""
        if "Boot-Menue" in text or "Boot-Menu" in text:
            seen = True
            break
        time.sleep(0.25)
    if not seen:
        return
    time.sleep(0.3)
    try:
        rfb_type_into(vm.rfb_port, "t", enter=False)
    except Exception:
        pass


def main():
    global VM
    if not STATE.exists():
        write_state(DEFAULTS)
    vm = VMManager(PORT)
    Handler.vm = vm
    VM = vm

    def _stop_signal(signum, frame):
        raise KeyboardInterrupt

    try:
        signal.signal(signal.SIGTERM, _stop_signal)
    except Exception:
        pass
    try:
        signal.signal(signal.SIGINT, _stop_signal)
    except Exception:
        pass

    try:
        srv = ThreadingHTTPServer(("0.0.0.0", PORT), Handler)
    except Exception as exc:
        print(f"rkos dashboard: kann Port {PORT} nicht binden: {exc}", file=sys.stderr, flush=True)
        raise SystemExit(1)
    srv.daemon_threads = True
    atexit.register(vm.shutdown)

    print(f"rkos dashboard on http://192.168.0.93:{PORT}/", flush=True)
    print(
        f"rkos browser vm: ws://0.0.0.0:{vm.ws_port}/ rfb :{vm.rfb_port} "
        f"(display :{vm.display})",
        flush=True,
    )
    vm.start_async()
    try:
        srv.serve_forever(poll_interval=0.5)
    except KeyboardInterrupt:
        pass
    finally:
        vm.shutdown()
        try:
            srv.server_close()
        except Exception:
            pass
        print("rkos dashboard stopped", flush=True)


if __name__ == "__main__":
    main()
