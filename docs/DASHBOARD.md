# rkos Dashboard & Browser-Emulator

Status: **verbindlich**. Python-Stdlib-Server mit noVNC, Live-Screenshots,
Testmatrix und Release-Downloads. Änderungen an Dashboard, Downloads oder
Assets aktualisieren dieses Dokument im selben Commit.

## 1. Start

```bash
python3 dashboard/server.py          # http://<host>:8787/
```

Wichtige Umgebungsvariablen:

| Variable | Bedeutung | Default |
|---|---|---|
| `RKOS_DASH_PORT` | HTTP-Port des Dashboards | `8787` |
| `RKOS_TESTS_FILE` | Pfad zur Testmatrix | `.live/tests.json` |
| `RKOS_DIST_DIR` | Verzeichnis der Release-Dateien | `dist/` |
| `RKOS_VM_RAM` | QEMU-RAM in MiB | `4096` |
| `RKOS_VM_WS_PORT` / `RKOS_VM_VNC_PORT` | noVNC-/RFB-Ports | `5701` / `5901` |
| `RKOS_VM_ESP` / `RKOS_VM_ESP_COPY` | Quell-/Browser-ESP | `build/esp.img` / `build/esp-browser.img` |
| `RKOS_VM_VARS_COPY` | NVRAM-Kopie | `build/vars-browser.fd` |
| `RKOS_VM_DISK` | persistente FAT32-Platte | `build/disk.img` |
| `RKOS_VM_MONITOR` / `RKOS_VM_SERIAL` | HMP-Socket / Serial-Log | `build/monitor.sock` / `.live/serial.log` |
| `RKOS_VM_LOG` / `RKOS_VM_PID` / `RKOS_VM_SCREEN` | QEMU-Log, PID, Screenshot | `.live/vm.log`, `.live/run/vm-browser.pid`, `.live/screen.png` |

Für einen zweiten Dashboard-Port werden Monitor/Serial/Screenshot/PID/ESP-Kopie
automatisch mit Suffix isoliert, damit die Live-Instanz auf `8787` unberührt
bleibt (`RKOS_VM_*` kann das überschreiben).

## 2. Routen

| Route | Inhalt |
|---|---|
| `/` | Dashboard: Emulator-Karte, Release-Downloads, Testmatrix, Fortschritt, Log |
| `/vm` bzw. `/vm.html` | Browser-Emulator mit noVNC und Restart |
| `/novnc/...` | vendored noVNC (vnc.html, core, app, vendor); `/novnc` → `/novnc/vnc.html` |
| `/events` | SSE-Stream mit State-Snapshots (ca. 0,7 s) |
| `/api/state` | JSON: Fortschritt, Tasks, Activity, Testmatrix |
| `POST /api/set?k=v` | State-Patch für Build-/Live-Tooling |
| `/api/tests` | JSON-Testmatrix aus `RKOS_TESTS_FILE` |
| `/api/verify` | Verify-Badge: `{ok,status,mode,counts,failed,...,value,source}` aus `build/verify/latest/summary.json` (Fallback `.live/tests.json#verify.latest`) |
| `/api/vm` | JSON-VM-Status (inkl. `disk`, `serial_tail`) |
| `/api/vm/health` | Boot-Health `{ok, stage, reason, last_lines[]}`; `stage` = stopped/booting/desktop/failed/timeout |
| `POST /api/vm` | Alias für den VM-Status (ohne Aktion) |
| `POST /api/vm/{start,stop,restart}` | VM starten/stoppen/neu starten |
| `POST /api/vm/terminal` | VM neu starten und Bootmenü-Terminal anfordern |
| `/screen.png` | letzter Screenshot aus dem QEMU-HMP-Monitor (Fallback `.live/screen.png`) |
| `/docs/...` | Projekt-Doku roh als `text/plain` (kein HTML-Rendering); `/docs` → `/docs/README.md` |
| `/assets/<name>` | Logo-Assets (Allowlist unten), `Cache-Control: public, max-age=86400` |
| `/favicon.ico` | `rkos-logo-32.png` als `image/png` |
| `/download/<name>` | Release-Downloads (Allowlist, `Content-Disposition: attachment`, Range/HEAD) |
| `/healthz` | kleiner JSON-Healthcheck |

### Allowlists

**Downloads** (`GET`/`HEAD /download/<name>`; keine Verzeichnisse, kein
Traversal, unbekannt → 404):

- `rkos-esp.img` (`application/octet-stream`)
- `rkos-esp.img.sha256`, `MANIFEST.txt`, `UTM-MANIFEST.txt` (`text/plain`)
- `README-UTM.md` (`text/markdown`)
- `rkos-qemu-mac.zip` (`application/zip`)
- `rkos.utm.zip` (`application/zip`, UTM-Bundle aus Referenz-Export)

`rkos.utm.zip` ist enthalten; Import in UTM 4.7.x bestätigt.

**Assets** (`GET`/`HEAD /assets/<name>`): nur `rkos-logo*.png`, flach und
unter `/assets/logo/...`. Andere Namen/Pfade → 404.

## 3. VM-Steuerung

- QEMU `-M virt -cpu cortex-a57` (bzw. Host-CPU in den macOS-Paketen),
  EDK2-PFlash aus `tools/firmware`, ESP-Kopie und Daten-Disk.
- Geräte: `virtio-blk-device` für ESP, zweite virtio-blk für die persistente
  FAT32-Datenplatte, `virtio-keyboard-device`, `virtio-tablet-device`, `ramfb`,
  VNC + WebSocket (noVNC).
- Die Datenplatte wird beim Start nur bei Fehlen/0 Byte angelegt
  (`mkfs.vfat -F32 -n RKOSDATA`, 32 MiB) und nie neu formatiert.
- Serial-Log `.live/serial.log`; Screenshots alle ~2,5 s über den HMP-Monitor.
- Health-Check: nach dem Start wird das Serial-Log beobachtet. Fehlt nach
  25 s `de: first frame`/`de: compositor` oder erscheint ein Fehlermuster
  (`package missing`, `no program could be started`, `exec /system/start failed`,
  `kernel segment is outside`, `de: panic`, `OUT OF MEMORY`), zeigt das
  Dashboard einen roten Banner mit Grund und den letzten 5 Serial-Zeilen.
- `POST /api/vm/restart` stoppt die Prozessgruppe und startet neu; Fehler
  (Port belegt, mkfs fehlt, Image gesperrt) kommen als JSON `{ok:false,error}`,
  der HTTP-Server bleibt erreichbar.
- PID/Monitor/Serial/Screenshot liegen unter `.live/` bzw. `build/`; beim
  Server-Shutdown wird QEMU mitbeendet.

## 4. Testmatrix

- Quelle: `.live/tests.json` (beliebig verschachtelt; Schlüssel werden auf
  kanonische IDs normalisiert).
- Kanonische Komponenten u. a. `kernel`, `terminal`, `gfx`, `de`, `compositor`,
  `linux-abi`, `syscalls`, `vfs`, `proc`, `apps/*`, `modloader` und
  **System-Paket** (ID `initramfs`, Anzeige „System-Paket“).
- QEMU-/E2E-IDs u. a. `qemu/browser-mouse`, `qemu/browser-keyboard`,
  `qemu/browser-fkeys`, `qemu/launcher`, `qemu/close-window`,
  `qemu/flicker`, `qemu/handover`, `qemu/restart`, `qemu/terminal-endpoint`,
  `qemu/disk-image`, `qemu/disk-recognition`, `qemu/disk-persistence`,
  `qemu/release-image`, `qemu/sound`, `qemu/utm`.
- Status: `pass` (grün), `running` (blau), `warn` (gelb/manuell),
  `pending` (offen), `fail` (rot), `unknown` (fehlende Datei/Einträge).
- **Verify-Badge** im Header liest `ok`/`status`/`counts` (nicht das optionale
  `badge`-Hilfsfeld): `PASS 42/60` grün, sonst rot; Tooltip mit Modus, Skip,
  Dauer und Quelle; Klick öffnet `TESTING.md`.
- Fehlt `.live/tests.json`, bleibt das Dashboard bedienbar und zeigt alle
  Komponenten als `unbekannt`.

## 5. Release-Downloads

- `dist/rkos-esp.img` – FAT32-ESP mit UEFI-Bootloader, Kernel und
  `\EFI\BOOT\system.rkos` (RKPK; Details `PACKAGE.md`).
- `dist/rkos-qemu-mac.zip` – macOS-Fallback (`rkos-esp.img`,
  `rkos-data.img`, `run-qemu-mac.sh`, README mit UTM-GUI-Anleitung),
  generiert aus `scripts/vm-spec.sh`.
- `MANIFEST.txt` – Version, Commit, Größen/Hashes des ESP.
- `UTM-MANIFEST.txt` – Größe/Hash des macOS-Pakets und Quell-ESP.
- `README-UTM.md` – Download-/Doku-Text für macOS.
- `dist/rkos.utm.zip` – UTM-Bundle (aus `scripts/vm-spec.sh` generierte
  Config: `virtio-ramfb`, virtio-keyboard/tablet, `virtio-sound-device`,
  Serial-Terminal, ESP- und Daten-qcow2), Import bestätigt.
- `scripts/make-release-image.sh` baut das ESP, `scripts/make-utm-bundle.sh`
  baut QEMU-macOS-Paket **und** UTM-Paket; `scripts/check-vm-parity.sh`
  prüft beide gegen die Spec.

## 6. Tests

- Assets/Favicon: `HEAD /assets/rkos-logo-64.png` → 200 `image/png`,
  `/favicon.ico` → 200; keine 404 aus dem HTML.
- Downloads: `HEAD /download/rkos-esp.img` → 200 + `Content-Length`;
  Download-Hash gegen Manifest; Traversal → 404.
- VM: `GET /api/vm` (running/ready/disk/serial_tail), `POST /api/vm/restart`,
  `/screen.png` 200, `/events` SSE.
- Testmatrix: `GET /api/tests` und Dashboard-Badges (pass/warn/pending).

## 7. Besitzer

Portal (`web-emu`).
