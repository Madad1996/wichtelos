# rkos – Rust-Betriebssystem für AArch64 (ARM64)

Zielplattform: **ARMv8-A / AArch64**, QEMU `virt` + EDK2-AArch64-Firmware.
„ARM 54 Bit“ gibt es nicht – umgesetzt ist **ARM64** (64-bit-Adressen, 48-bit VA, 4 KiB-Seiten, 4-Level-Paging).

## Status

| Phase | Inhalt | Status |
|---|---|---|
| 0 | Toolchain, QEMU/EDK2 lokal, ESP-Builder, Testharness, Live-Dashboard | ✅ |
| 1 | UEFI-Bootloader mit Terminal (Line-Editor, 19 Kommandos, RAMFS) | ✅ 38+24 Tests |
| 2 | Bare-Metal-Kernel: 4-Level-MMU, Exceptions, Heap, Timer, Shell | ✅ |
| 2b | Handover: Bootloader lädt Kernel-ELF, ExitBootServices, Sprung nach `kmain` | ✅ |
| — | `fetch`: fastfetch-artige Boot-Übersicht (Logo + Systeminfo) | ✅ |
| — | Framebuffer: `rkos-gfx` + ramfb-Treiber + Boot-Demo 1024x768 | ✅ |
| — | Browser-Emulator: noVNC im Dashboard, Tastatur, Screenshots | ✅ |
| 3 | GICv2, Timer-IRQs, virtio-keyboard/tablet/blk, grafisches Terminal, Desktop, Maus | ▶ |
| 4 | Apps als eigene ELF-Binaries im FS (Initramfs), VFS, Syscall-ABI, EL0 | ▶ |
| 5 | Härtung, SMP, Doku, echtes Board | geplant |

## Bootkette

```
EDK2 (AAVMF)  ->  \EFI\BOOT\BOOTAA64.EFI  (Rust-Bootloader)
                     |  Boot-Menü (5 s, k=Kernel / t=UEFI-Terminal)
                     |  liest \EFI\BOOT\rkos-kernel.elf + apps.rkos (Initramfs)
                     |  lädt PT_LOAD-Segmente nach 0x40200000
                     |  baut BootInfo v2 (Memory-Map, GOP-Framebuffer, Initramfs)
                     |  ExitBootServices, MMU/Caches aus, Cache-Clean
                     v
                  Kernel _start (EL1, MMU aus, x0 = BootInfo)
                     |  Stack + BSS, VBAR_EL1, PL011
                     |  MMU 4-Level (identity + high-half), Heap, Timer
                     |  ramfb 1024x768 + Grafik-Demo
                     |  Initramfs mounten -> /bin/terminal.elf per modloader
                     |  oeffnen (sonst einkompilierte Fallback-Apps)
                     v
                  fetch-Übersicht  ->  Shell `rkos:/> `
```

## Grafik

- `crates/gfx` (`rkos-gfx`, no_std): Framebuffer, Farben, Linien/Kreise/Rechtecke mit Clipping,
  8x16-Font (CC0), Bitmaps (RGB565/RGBA mit Alpha), Scroll, PPM-Renderer für Host-Tests.
- `crates/drivers/src/ramfb.rs`: fw_cfg-DMA + QEMU-ramfb (XRGB8888, 1024x768).
- Bootscreen: `rkos-bootsplash` (Logo, sechs Stages, Fortschrittsbalken) auf ramfb/GOP; die frühere gfx-Demo läuft nicht mehr im Boot.
- Screenshot-Test: `scripts/bootsplash-test.sh` (frühe/mittlere Stage + Desktop, Logo, Bootzeit; UART-only-Gegenprobe).

## Tests

- `crates/terminal`: 38 Unit- + 24 Integrationstests (Host).
- `crates/gfx`: 11 Host-Tests + Host-Render-Beispiel.
- QEMU: `scripts/qemu-test.py` (UEFI-Boot, Eingabe nach Prompt), `scripts/qemu-kernel-test.sh`
  (Kernel direkt), `scripts/handover-test.sh` (UEFI→Kernel+Eingabe+Screenshot), `scripts/smoke.sh`.

## Bekannte Lücken (nächste Schritte)

1. **Interaktives Terminal im Browser**: Der Kernel spricht PL011 (seriell); noVNC leitet Tastatur an
   virtio-keyboard. Für Tippen im Browser braucht der Kernel einen virtio-keyboard-Treiber und eine
   Textkonsole auf dem Framebuffer (fbcon).
2. **IRQs**: GICv2 + Generic-Timer-Interrupts (heute pollend/`wfi`).
3. **Persistenz**: virtio-blk + VFS (heute RAMFS im Terminal-Crate).
4. **Userland**: EL0, Syscalls, eigener Scheduler.
5. **SMP**: heute 1 CPU aktiv (QEMU `-smp 2`, Secondary-Cores parken via PSCI).

## Phase 5 (beschlossen): Kernel minimal – Userland-first

**Entscheidung:** Erst Persistenz (`/disk`, FAT32) und GameBoy fertigstellen, **danach** wird der
Kernel auf das Notwendige reduziert. Zielbild: *Der Kernel bootet nur bis zu einem Terminal-Prozess;
alles andere ist ein EL0-Binary aus dem Dateisystem und von dort startbar.*

### Was im Kernel bleibt

| Aufgabe | Modul/Crate |
|---|---|
| Boot-Handover, Stack, BSS, `VBAR_EL1` | `rkos-kernel-boot` |
| MMU (4-Level, identity+high-half), Heap, Frame-Allocator | `rkos-mm` |
| Exceptions, IRQ (GICv2), Timer | `rkos-arch` |
| UART-Konsole (Notausgang), Panic | `rkos-drivers::uart` |
| Blockgeräte (virtio-blk), Framebuffer/Input-Geräte | `rkos-drivers` |
| VFS-Kern: Mounts, Inodes, Page-Cache-Stub, Syscall-Einstieg | `rkos-vfs` |
| EL0-Prozessverwaltung, Syscalls, Scheduler, Signale | `rkos-usermode`, `rkos-proc`, `rkos-syscalls` |
| ELF-Loader für Userland | `rkos-usermode::elf` |

### Was aus dem Kernel verschwindet (Userland)

| Heute im Kernel | Wird |
|---|---|
| `desktop.rs` (397 Zeilen) | EL0-Compositor-Prozess (`rkos-de` + Framebuffer/Input über Syscalls) |
| `appfs.rs` (224) | `init`-Prozess, der Apps nachlädt (`exec`) |
| `gfx_demo.rs` (510) | Beispiel-Programm im Userland (`/bin/gfxdemo`) |
| `fbcon.rs` (357) | `gettty`/`fbterm`-Programm oder Bibliothek im Userland |
| `console.rs`/`console_dual.rs` | Device-Dateien `/dev/tty`, `/dev/console` + Termios |
| `linux.rs` (Linux-ABI-Start) | `init` startet Programme; Kernel bietet nur Syscalls |

### Migrationsschritte

1. **S1 – `/init` als EL0-Prozess:** Kernel lädt `/init` (oder `/bin/sh`) aus dem Initramfs,
   übergibt Konsole/VFS, wartet auf `exit`. Kein In-Kernel-Shellcode mehr.
2. **S2 – Geräte im Userland:** `/dev/fb0` (mmap des Framebuffers) und `/dev/input0`
   (Event-Queue, virtio-input) als Syscall-Schnittstelle; DE läuft als Prozess.
3. **S3 – Prozessmodell:** `fork`/`execve`/`wait4`/`pipe` auf `rkos-proc` aufschalten
   (Scheduler + `AddressSpace`-Clone), damit `init` Dienste starten und BusyBox-Pipelines laufen.
4. **S4 – Kernel-Diät:** `desktop`, `appfs`, `gfx_demo`, `fbcon`, `console*` entfernen;
   Zielgröße `< 1500` Zeilen Kernel-Glue (ohne Treiber-Crates), nur `kernel_main`,
   `init`-Start, Panic, Notkonsole.


## Phase 6 (2026-12-03): Kernel-Diät, Stufe A+B

Verbindliche Struktur: `docs/STRUCTURE.md`. Das Gate ist ab jetzt scharf:
`crates/kernel/**` darf nicht mehr von `rkos-de`, `rkos-theme`,
`rkos-compositor`, `rkos-bootsplash`, `rkos-gfx` oder `rkos-app-abi` abhängen.

| Schritt | Was fliegt raus | Wann |
|---|---|---|
| A1 | `desktop.rs`, `appfs.rs`, `fbcon.rs`, `gfx_demo.rs`, `console_dual.rs`, `settings.rs`, `sound.rs`, `fbcache.rs` | **jetzt** |
| A2 | Kernel-Deps `rkos-de`, `rkos-gfx`, `rkos-compositor`, `rkos-bootsplash`, `rkos-app-*`, `rkos-app-abi`, `rkos-modloader`, `rkos-audio` | **jetzt** |
| A3 | Bootsplash- und `fbcon-terminal`-Features; `gop-*`-Testcode | **jetzt** |
| B1 | `/init` als erster EL0-Prozess (Testprogramm aus dem Initramfs), UART-Notkonsole bleibt | **jetzt** |
| B2 | `/dev/fb0` (mmap, BootInfo-Format) und `/dev/input0` (Key/Pointer-Events) im VFS | als Nächstes (VFS/Syscalls) |
| C | `de.elf` als `/init`-Kind, Fenster/Theme/Compositing komplett im Userland | nächste Runde |
| D | Apps als Prozesse (`fork`/`execve`); `modloader`/`appfs` endgültig weg | danach |
| E | Kernel-Glue < ~2.000 Zeilen, nur Boot/MMU/IRQ/Timer/VFS/Prozesse/Syscalls | Abschluss |

Der Kernel startet nach A/B nur noch:
1. Arch/MMU/Heap/IRQ/Timer/RTC/Watchdog,
2. VFS + Initramfs,
3. `/init` (EL0) über `rkos-usermode`/`rkos-syscalls`,
4. bei fehlendem `/init`: UART-Notkonsole (`rkos-terminal` mit `KernelUartIo`),
5. Panic/Halt.

## Struktur-Migration (`docs/STRUCTURE.md`)

Verbindliche Reihenfolge für die Trennung Kernel/Userland:

| Schritt | Inhalt | Status |
|---|---|---|
| A1 | `FbInfo`/`FbFormat` in `rkos-common`; `RawFramebuffer` in `rkos-drivers`; `ramfb` liefert nur noch Raw; `rkos-drivers` verliert `rkos-gfx` | ✅ |
| A2 | `/dev/fb0` (mmap) + `/dev/input0` als Rohschnittstelle; Kernel zeichnet nicht mehr | ▶ (Vulcan/Devices) |
| B | Kernel-eigene `fbcon`/`appfs`/`desktop`-Glue entfernen; Desktop wird Prozess (`de.elf`) | geplant |
| C | `rkos-de`/`rkos-theme`/`rkos-compositor`/`rkos-gfx`/`rkos-app-abi` aus den Kernel-Deps streichen; Gate scharf schalten | geplant (Vulcan) |

Abnahme A1: `cargo tree -p rkos-drivers` enthält kein `rkos-gfx`; Kernel baut;
QEMU-Screenshot bleibt gruen.

## Phase C – Desktop als Prozess (`de.elf`)

Der Desktop ist ein normaler Userland-Prozess. Der Kernel kennt weder Fenster
noch Theme; er stellt nur Ressourcen bereit. Der Prozess wird von
`/system/start` (Nachfolger von `/init`, siehe `docs/PACKAGE.md`) gestartet.

### Prozess-Schnittstelle

| Ressource | Schnittstelle | DE-Nutzung |
|---|---|---|
| Framebuffer | `/dev/fb0`: `RKIO_FB_INFO` (`RkFbInfo`), `RKIO_FB_MODE_GET/SET`, `RKIO_FB_FLUSH`; `mmap` | `SysIo` baut `Framebuffer` + `Desktop::set_screen_size`; `render_present` schreibt in den Puffer |
| Eingabe | `/dev/input0` (Linux-evdev-Teilmenge, 16-Byte-Events) | `InputDecoder` → `InputEvent` → `pointer_move_to`/`handle_key`/`pointer_button` |
| Zeit | `clock_gettime(CLOCK_MONOTONIC/REALTIME)`, `clock_nanosleep` | `pointer_tick`, Klick-Ring, Fade, Frame-Pacing, Taskbar-Uhr |
| Settings | VFS: `/disk/rkos/settings.conf`, Fallback `/etc/rkos/settings.conf` | `rkos_config::parse`, `Desktop::set_theme_name`, `format_clock` (DE, nicht Kernel) |
| Fremde Apps | `/run/de.sock` (AF_UNIX `SOCK_SEQPACKET`, `memfd` + `SCM_RIGHTS`) | Surface-Server (docs/SURFACE.md) |

### Syscall-Liste (Linux-AArch64-Nummern aus `rkos-linux-abi`)

| Syscall | Zweck |
|---|---|
| `openat`/`close`/`read`/`write` | `/dev/fb0`, `/dev/input0`, Settings-Datei, Logs (fd 2) |
| `ioctl` | `RKIO_FB_INFO`, `RKIO_FB_FLUSH` (später `MODE_GET/SET`) |
| `mmap`/`munmap` | Framebuffer, Shm-Puffer |
| `clock_gettime`/`clock_nanosleep` | Zeit + Pacing |
| `memfd_create` | Shm-Puffer der Clients |
| `socket`/`bind`/`listen`/`accept`/`connect` | `/run/de.sock` |
| `sendmsg`/`recvmsg` (+ `SCM_RIGHTS`) | Nachrichten + Fd-Weitergabe |
| `poll`/`ppoll` | Event-Loop (Input + Socket) |
| `exit_group` | Prozessende |

### Aufbau

* `crates/de-bin` – Prozess-Binary `de.elf`:
  * `src/main.rs` – ELF-Einstieg `_start`, Panic-Handler, Allocator,
  * `src/process.rs` – `DeProcess`-Loop (testbar über `Io`),
  * `src/sys.rs` – Linux-ABI-Syscalls, `/dev/fb0` (RKIO), `/dev/input0`,
    `clock_gettime`, Settings-Datei,
  * `src/surface_server.rs` – Fremd-Surfaces als DE-Fenster,
  * `src/input.rs`/`src/clock.rs` – evdev-Decoder, Uhr-Formatierung.
* `crates/surface` – Protokoll-Crate (Wire, Registry, Damage, Routing,
  Client-API), host-getestet.
* `scripts/build-de-elf.sh` – baut `build/de.elf`.

Bis Phase B/C vollständig sind, gilt weiter: der Kernel darf `render_present`
aufrufen, aber keine UI-Politik enthalten.
