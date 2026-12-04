# rkos Kernel

Status: **verbindlich**. Der Kernel bootet, verwaltet Hardware/Speicher/Zeit und
startet `/system/start` im Userland. Er enthält **keine** UI-, Theme- oder
App-Politik (siehe [`STRUCTURE.md`](STRUCTURE.md), Gate in
`scripts/check-layering.sh`). Details zur Boot-Kette in [`BOOT.md`](BOOT.md),
zu Prozessen in [`PROCS.md`](PROCS.md), zu den Schichten in
[`STRUCTURE.md`](STRUCTURE.md).

**Pflege:** Jede Änderung am Kernel aktualisiert dieses Dokument im selben
Commit (Boot-Reihenfolge, neue/entfernte Module, Geräte, Syscalls,
Prozess-Anbindung, Tests).

## 1. Aufgaben

| Bereich | Modul |
|---|---|
| Boot/Einstieg | `lib.rs` (`kernel_main`), `kernel-boot` (`_start`, Stack, BSS), `smp.rs` (MPIDR-Park) |
| MMU | `crates/mm` (4-Level, 48-bit VA, Identity-Map, Device-MMIO) |
| Heap | `crates/mm` (Free-List, 20 MiB `.bss`, `alloc`-Global) |
| IRQ/Exceptions | `crates/arch` (VBAR, Frames), `drivers::gic` (GICv2, Timer-PPI) |
| Zeit | `clock.rs` (PL031 + CNTPCT), `watchdog.rs` (100 Hz Heartbeat) |
| Logging | `crates/log` (16-KiB-Ring, `logln!`/`logln_level!`), `rklog` im Terminal; Format in [`LOGGING.md`](LOGGING.md) |
| Treiber | `crates/drivers` (UART, virtio-mmio, input, blk, ramfb), `crates/pci`; `usb.rs` nur für `usb-selftest` |
| Dateisystem-Rahmen | `crates/vfs` (Mounts, FileTable, DevFs), RKPK-Paket via `crates/pkg` |
| Geräte | `/dev/fb0`, `/dev/input0`, `/dev/rtc` als VFS-Devices (Rohdaten); `/dev/console`, `/dev/null`, `/dev/tty` |
| Prozesse | `process_api.rs` + `crates/proc` (`clone`/`execve`/`wait4`, sequenzielles Modell) |
| Syscalls | `crates/syscalls` + `crates/linux-abi` (Linux-Nummern, RKIO-ioctls) |
| Module | `modules.rs` + `crates/module-loader`; ABI in `crates/module-abi` |

Nicht im Kernel: Desktop, Fenster, Theme, Palette, Launcher, Sound-Auswahl,
App-Laden, Dateisystem-Treiber (FAT liegt im Modul).

## 2. Boot-Reihenfolge

```
UEFI -> Bootloader -> kernel.elf (EL1)
  UART + Logging
  BootInfo prüfen (v3; v1/v2 -> klare Meldung + Halt; Direktboot -> Rescue)
  MPIDR-Check: nur Affinität 0 setzt Stack/BSS/VBAR und läuft weiter;
  weitere vCPUs schreiben ihre MPIDR nach RKOS_SECONDARY_MPIDR und parken in wfe
  MMU-Init (Identity-Map vom Bootloader)
  Heap
  clock::init()                      PL031 + CNTPCT
  optionale Boot-Selftests
  watchdog::start()                  GIC + 100-Hz-Timer-IRQ
  modules::init()                    RKPK scannen, ET_REL laden/validieren
  process::run():
    Pkg::open(package_base, package_size)
    Vfs::from_pkg(pkg)               Wurzel-Overlay (PkgFs ro + TmpFs), /dev
    /dev/fb0 (ramfb/BootInfo) + /dev/input0 (virtio-input)
    /system/start als PID 1 (EL0)
  Rescue-Shell (UART)                nur wenn Paket/Start fehlt oder /system/start endet
```

Wichtig: `modules::init()` läuft **vor** dem VFS-Mount und liest das RKPK-Paket
direkt. Es gibt **kein SMP-Bring-up**: Firmware/PSCI kann weitere vCPUs
starten, `_start` prüft `MPIDR_EL1` vor dem ersten Stack-/BSS-Zugriff und parkt
sie. Der Boot-Log nennt die erste geparkte MPIDR; `-smp 1` ist trotzdem die
getestete Konfiguration. Die virtio-Treiber werden nicht global in einer Schleife gestartet:
`virtio-input` wird beim Geräte-Setup geclaimt, ramfb nur für `/dev/fb0`
initialisiert; `virtio-blk`/`snd` haben keinen generischen Boot-Init.

Log-Marker: `rkos kernel: boot OK`, `MMU enabled`, `module: ... geladen`,
`proc: System-Paket geoeffnet`, `proc: start /system/start`,
`de: compositor ...` (nur wenn `/system/start` das DE-Paket ist).

### Aktueller Modul-Stand

`modules.rs` lädt und validiert `/modules/*.ko` (ET_REL, ABI 1) und loggt
`module: /modules/fat32.ko geladen (...)`. Danach ruft `modules.rs`
`init(&KernelApi)` auf, implementiert `KernelApi.block` ueber `virtio-blk`
und mountet nach erfolgreicher Registrierung `Vfs::mount_disk_module("fat32")`.
Boot-Log: `block: virtio-blk 0 (N Sektoren)`, `module: fat32 init ok`,
`vfs: /disk gemountet (fat32)`; ohne Gerät/Modul bleibt der Boot sauber.

## 3. Schnittstellen nach außen

- **BootInfo v3** (`crates/common`): `package_base/package_size`,
  Speicherkarte, Framebuffer-Deskriptor. v1/v2 werden vom Kernel abgelehnt.
- **Syscalls** (`docs/INTERFACES.md`): Linux-kompatible Nummern für
  Kompatibilität, rkos-eigene `RKIO_FB_*` für Geräte; Prozess-Syscalls
  (`clone`/`execve`/`wait4`) laufen über `process_api.rs`. Der EL0-Supervisor
  (`process.rs`) ist **rkos-Prozessverwaltung**; `linux-abi` ist nur die
  Syscall-/ELF-Kompatibilitätsschicht, kein Bestandteil des Supervisors.
- **Module-ABI** (`docs/PACKAGE.md`, `crates/module-abi`): `KernelApi`,
  `FsOps`, `BlockApi` (append-only Erweiterung). Die Block-Anbindung ist
  implementiert: `modules.rs` reicht `virtio-blk` als `disk0` an das Modul und
  mountet danach `/disk`.
- **Reboot/Userland-Restart:** `reboot(2)` (142) ist ein harter PSCI-Reset;
  mit dem privaten Kommando `RK_REBOOT_CMD_USERLAND_RESTART` in `a2` und
  PID 1 darf der DE stattdessen nur das Userland neu starten (Adressräume,
  Fds, SHM-Arena werden abgebaut, `/system/start` startet frisch). Details:
  [DE.md](DE.md#53-userland-restart), [PROCS.md](PROCS.md).
- **Liveness:** `kill(pid, 0)` ist implementiert (0 = lebt, `-ESRCH` = weg);
  Signale werden weiterhin nicht zugestellt.

## 4. Regeln

1. Keine UI-/Theme-/Palette-Imports, keine Farb-Literale (Gate).
2. Keine Dateisystem-Treiber im Kern (nur Rahmen; FAT als Modul).
3. Kein App-Loader im Kern (Prozesse starten via `execve`).
4. Fehlende Hardware/Module dürfen den Boot nicht verhindern.
5. Jede Kernel-Änderung aktualisiert dieses Dokument im selben Commit.

## 5. Tests

| Test | prüft |
|---|---|
| `scripts/handover-test.sh` | Bootloader → Kernel → `/system/start` (paketabhängig) |
| `scripts/package-test.sh` | RKPK-Roundtrip, Lookup, CRC-/Magic-Fehler |
| `scripts/phase-b-test.sh` | EL0-Testprogramm zeichnet über `/dev/fb0`, liest `/dev/input0` |
| `scripts/linux-abi-test.sh` | EL0/`execve`-Pfad, Syscall-Marker |
| `crates/module-abi` / `crates/module-loader` | ABI-Layout, ET_REL/Relokationen, reales `fat32.ko` (Host-Tests) |
| `build/esp-proc-test.img` + `build/proc-test.log` | fork/execve/wait4, Zombie-Reaping, ENOENT/ECHILD (QEMU) |
| `scripts/check-layering.sh` | Schichtregeln (Pflicht in `smoke.sh`) |
| `scripts/verify-all.sh` | Gesamt-Gate: Layering, VM-Parität, Host-Tests, Builds, QEMU-E2E (siehe [TESTING.md](TESTING.md)) |
| `scripts/smoke.sh --full` | Gesamtmatrix; die alten DE-/Maus-Checks sind mit der Userland-Migration noch nicht umgestellt |

## 6. Besitzer

Vulcan (`kernel-core`) für Kern/Boot/Abbau; Helios (`fbconsole`) für
Arch/IRQ/Treiber; Boots (`uefi-boot`) für den Handoff; Archive (`vfs`) für
VFS/RKPK; Conductor (`proc`) für die Prozess-Anbindung.
