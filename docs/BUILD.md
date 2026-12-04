# Bauen und Starten

## Voraussetzungen

- Rust stable (`~/.cargo/bin`, **nicht** im PATH der Login-Shell)
- Ziele: `aarch64-unknown-uefi`, `aarch64-unknown-none`
- QEMU + EDK2-AArch64: `scripts/setup-qemu.sh` (lädt nach `tools/`, kein root nötig)

## Workspace

Jedes Crate mit eigenem Target ist ein **eigener Build** (eigene `.cargo/config.toml`),
weil Cargo pro Workspace nur ein Ziel bauen kann:

| Crate | Befehl | Ziel |
|---|---|---|
| `crates/common` | `cargo build -p rkos-common` (Wurzel) | Host |
| `crates/terminal` | `cd crates/terminal && cargo test` | Host |
| `crates/gfx` | `cd crates/gfx && cargo test` | Host |
| `crates/de` | `cd crates/de && cargo test` | Host |
| `crates/bootloader` | `cd crates/bootloader && cargo build --release` | `aarch64-unknown-uefi` |
| `crates/kernel/kernel` | `cd crates/kernel/kernel && cargo build --release` | `aarch64-unknown-none` |
| `crates/kernel/kernel-boot` | `cd crates/kernel/kernel-boot && cargo build --release` | `aarch64-unknown-none` |

## Komplett-Build + Smoke-Test

```bash
export PATH="$HOME/.cargo/bin:$PATH"
scripts/setup-qemu.sh         # einmalig
scripts/smoke.sh              # Terminal-Tests + Kernel-Boot + UEFI-Boot
scripts/verify-all.sh --quick # Layering + VM-Paritaet + Host-Tests (Pre-Push)
scripts/verify-all.sh         # zusaetzlich Builds + QEMU-E2E, ca. 6 min
```

`verify-all.sh` schreibt seinen Report nach `build/verify/<timestamp>/`
(`summary.txt`, `summary.json`, Logs, PNGs) und spiegelt das Ergebnis nach
`.live/tests.json`; das Dashboard liest es ueber `/api/verify`. Details:
[TESTING.md](TESTING.md).

## Skripte und Sperren

| Skript | Zweck |
|---|---|
| `scripts/vm-spec.sh` | **eine Quelle** fuer Maschine, CPU, Accel, RAM, SMP, Geraete, Disks und Serial |
| `scripts/make-utm-bundle.sh` | erzeugt aus der Spec `run-qemu-mac.sh` + UTM-`config.plist` und die macOS-Zips |
| `scripts/check-vm-parity.sh` | prueft die generierten Artefakte gegen die Spec (laeuft in `verify-all --quick`) |
| `scripts/verify-all.sh` | Gesamt-Gate (`--quick`, `--no-qemu`), `flock` gegen Parallel-Laeufe |
| `scripts/install-hooks.sh` | installiert den lokalen `pre-push`-Hook (`verify-all --quick`) |
| `scripts/mac-ctl.sh` | steuert die Mac-VM ueber den QEMU-Monitor per SSH (`status`, `serial`, `shot`, `key`, `type`, `cmd`, `restart`) |

Schwere Builds (`build-apps.sh`, `build-de-elf.sh`, `make-release-image.sh`,
`build-esp.sh`, `build-x86.sh`, `make-utm-bundle.sh`, `verify-all.sh`) teilen
sich `build/.build.lock` (`flock`, reentrant ueber
`scripts/lib/build-lock.sh`): parallele Laeufe warten statt sich in denselben
Cargo-Targets und `build/`-Artefakten zu stoeren.

## Images bauen

```bash
(cd crates/kernel/kernel-boot && cargo build --release)
(cd crates/bootloader && cargo build --release)
scripts/build-esp.sh \
  crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi \
  build/esp.img 64 \
  crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel
```

Die ESP enthält `\EFI\BOOT\BOOTAA64.EFI` (Bootloader) und `\EFI\BOOT\rkos-kernel.elf`.

## Starten

| Kommando | Zweck |
|---|---|
| `scripts/run-qemu.sh` | interaktiv, `-nographic` (Serial + Tastatur) |
| `scripts/run-qemu.sh --live` | VNC + HMP-Monitor (für Dashboard) |
| `python3 scripts/qemu-test.py --expect ...` | headless Test mit Eingabe nach Prompt |
| `scripts/qemu-kernel-test.sh` | Kernel direkt (`-kernel`, schnell) |
| `scripts/handover-test.sh` | kompletter UEFI→Kernel-Boot + Screenshot |
| `scripts/bootsplash-test.sh` | Bootscreen-Test (Screenshots + UART-only) |
| `scripts/make-utm-bundle.sh` | macOS-Pakete (UTM + QEMU-Fallback) aus `scripts/vm-spec.sh` |
| `scripts/mac-ctl.sh` | Mac-VM ueber den QEMU-Monitor steuern (Screenshot, Tastatur, Serial) |

Beenden: `Strg+A`, dann `X` (QEMU-nographic).

## Umgebungsvariablen

| Variable | Bedeutung | Default |
|---|---|---|
| `RKOS_RAM` | QEMU-RAM in MiB (Skripte) | `4096` |
| `RKOS_VM_RAM` | QEMU-RAM der Browser-VM | `4096` |
| `RKOS_DASH_PORT` | Dashboard-Port | `8787` |
| `RKOS_VM_WS_PORT` / `RKOS_VM_VNC_PORT` | Browser-VM-Ports | `5701` / `5901` |

## Live-Dashboard

```bash
python3 dashboard/server.py          # http://<host>:8787/
curl -X POST .../api/vm/restart      # VM neu starten
curl -X POST .../api/vm/terminal     # VM neu starten + UEFI-Terminal wählen
python3 scripts/vnc-type.py 5901 "help"
```

### Browser-VM bedienen

`http://<host>:8787/vm` (oder der Emulator-Bereich im Dashboard) zeigt den
rkos-Desktop über noVNC. **Einmal in das Bild klicken**, damit Maus und Tastatur
vom Browser an den Gast gehen (`view_only=false`).

- Startmenü (Klick aufs `rkos`-Logo oder **F12**): Einträge aus `/apps`
  (**Terminal**, **Sysinfo**, **Dateien**, **GameBoy**, …) starten ein Fenster.
- **F1** = Hilfe ein-/ausblenden, **F5**/**Strg+R** = Userland-Restart,
  **F9** = FPS/Profiler-Overlay, **Esc** = Hilfe schließen. Apps startet man
  über das Startmenü oder `run <name>` im Terminal; die in der Hilfe noch
  gelisteten `F2–F8` sind Legacy ohne Handler.
- **X** in der Fenster-Titelleiste schließt das Fenster; die Taskbar zeigt die
  offenen Fenster und holt sie per Klick nach vorne.
- Die Maus wird als absolute Position übertragen (virtio-tablet), der
  rkos-Cursor folgt dem Browser-Cursor.

### Komponenten-Testmatrix

Das Dashboard liest `.live/tests.json` und zeigt daraus die Matrix für
`kernel`, `terminal`, `gfx`, `de`, `compositor`, `linux-abi`, `syscalls`, `vfs`,
`proc`, `apps/*`, `modloader` und das **System-Paket (RKPK)**. Das Format ist flexibel; die
Schlüssel werden normalisiert (`rkos-gfx` (Crate `crates/gfx`) und `gfx` sind
gleichwertig), Werte sind z. B. `pass`, `fail`, `running`, `pending`:

```json
{
  "crates": {"rkos-gfx": "pass", "rkos-compositor": "running"},
  "apps": {"terminal": "pass", "files": "pass"},
  "qemu": {"handover": "pass", "browser-mouse": "pass"}
}
```

Fehlt die Datei oder ist sie unlesbar, zeigt das Dashboard alle Komponenten als
**unbekannt**; der Rest der Seite bleibt bedienbar. Zusätzliche Schlüssel (z. B.
`qemu`) erscheinen als eigene Gruppe. Die `linux-abi`-Kachel verlinkt auf die
Detaildoku [LINUX-ABI.md](LINUX-ABI.md).

