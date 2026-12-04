# rkos – Dokumentation

![rkos](../assets/logo/rkos-logo-256.png)

Ein Betriebssystem in Rust für **AArch64 (ARM64)**, das in QEMU `virt` mit
EDK2-UEFI bootet. Kein Linux, kein POSIX: eigene Bootkette, eigener Kernel,
eigene Treiber, eigenes Desktop-Environment.

## Einstieg

| Dokument | Inhalt |
|---|---|
| [KERNEL.md](KERNEL.md) | Kernel: Boot, MMU, IRQ, Zeit, /system/start |
| [BOOT.md](BOOT.md) | Bootkette, BootInfo v3, Handoff |
| [DE.md](DE.md) | Desktop-Prozess, WM, Startmenü, Logo |
| [VFS.md](VFS.md) | VFS-Rahmen, RKPK, FAT-Modul, /dev |
| [PROCS.md](PROCS.md) | Prozesse, Syscalls, EL0 |
| [INPUT.md](INPUT.md) | Tastatur/Maus/USB-HID, /dev/input0 |
| [AUDIO.md](AUDIO.md) | virtio-snd, PCM, Mixer, System-Sounds |
| [DASHBOARD.md](DASHBOARD.md) | Dashboard, Browser-Emulator, Downloads |
| [AGENTS.md](AGENTS.md) | Agenten-Aliase, technische Session-Adressen, Status (retired/fertig/aktiv) |
| [GRAPHICS.md](GRAPHICS.md) | **Grafik-API:** Treiber → `/dev/fb0`/RKIO → DE-Compositor → Surface-Client → `rkos-gfx` |
| [STRUCTURE.md](STRUCTURE.md) | **Verbindliche Struktur:** Kernel bootet nur, Desktop/Apps sind Userland-Prozesse, Schicht-Gate |
| [PACKAGE.md](PACKAGE.md) | **System-Paket (RKPK):** eigenes rkos-Paketformat `system.rkos`, ersetzt das ustar-Archiv |
| [RKPKG.md](RKPKG.md) | **Paketmanager Stufe 1:** `rkpkg install/list/info/remove`, Manifest, Registry `/disk/pkg/db.tsv` |
| [ARCHITECTURE.md](ARCHITECTURE.md) | Schichten, Bootkette, Speicherlayout, Datenflüsse, Modulgrenzen |
| [ABI.md](ABI.md) | Übergabevertrag Bootloader → Kernel (`BootInfo`, Register, Caches), Exception-Frame, VA-Layout |
| [INTERFACES.md](INTERFACES.md) | Jede öffentliche Schnittstelle zwischen den Komponenten, wer wen aufruft, wie man eine neue Komponente anbindet |
| [DRIVERS.md](DRIVERS.md) | PL011, ramfb/fw_cfg, virtio-mmio, virtio-input, Generic Timer, MMIO-Fenster |
| [BUILD.md](BUILD.md) | Workspace-Layout, Targets, Bauen, Testen, Live-Dashboard, Umgebungsvariablen |
| [TESTING.md](TESTING.md) | Alle Testwege (Host-Tests, QEMU-Smoke, Handover, Grafik, Browser) |
| [BOOT-IMAGES.md](BOOT-IMAGES.md) | Release-ESP, UTM-/QEMU-Pakete für macOS, QEMU-Kommandozeilen |
| [PERFORMANCE.md](PERFORMANCE.md) | Gemessene FPS, volatile-/RAM-Pfad, RAM-Schatten, Direct-Surface |
| [X86_64.md](X86_64.md) | x86_64-Meilenstein (Steam Deck) und macOS/M1 nativ (AArch64/HVF) |
| [CODE-AUDIT.md](CODE-AUDIT.md) | Offene und abgehakte Audit-Punkte (Stand 2026-12-03) |
| [PLAN.md](PLAN.md) | Phasenplan und aktueller Stand |
| [DEV.md](DEV.md) | Arbeitsregeln für Mitentwickler/Agenten |

## In fünf Minuten

```
EDK2-UEFI
  └─ \EFI\BOOT\BOOTAA64.EFI        Rust-Bootloader (crates/bootloader)
       ├─ Boot-Menü [k]/[t]
       ├─ lädt \EFI\BOOT\rkos-kernel.elf  (ELF64-Parser, PT_LOAD → 0x4020_0000)
       ├─ baut BootInfo (Memory-Map, GOP-Framebuffer, cmdline)
       ├─ ExitBootServices, MMU/Caches aus, Cache-Clean
       └─ Sprung: x0 = BootInfo, PC = Kernel-Entry
            └─ _start (crates/kernel/kernel-boot/src/boot.rs)
                 ├─ Stack setzen, BSS nullen, VBAR_EL1 installieren
                 └─ kernel_main(boot_info)  (crates/kernel/kernel/src/lib.rs)
                      ├─ UART, Timer
                      ├─ MMU: 4-Level, identity + high-half, RAM dynamisch
                      ├─ Heap: 20 MiB
                      ├─ ramfb: 1024x768 XRGB8888
                      ├─ /system/start (de.elf, PID 1) im EL0
                      └─ DE startet das Terminal, Apps als Surface-Clients
```

## Grundprinzipien

1. **Alles ist Rust, `no_std` + `alloc`.** Keine C-Bibliotheken, keine Firmware nach dem
   Handover (außer UEFI-Runtime für Reboot/Uhrzeit im Bootloader).
2. **Klare Schichtung.** Hardwarezugriff nur in `kernel/src/{arch,drivers}`; dazwischen
   liegen generische Traits (`TextIo`, `App`), damit Logik auf dem Host testbar bleibt.
3. **Plattformunabhängige Crates.** `rkos-terminal`, `rkos-gfx`, `rkos-de` kennen keine
   MMIO-Adressen und laufen in Host-Tests.
4. **Jede Phase hat einen QEMU-Test.** Ein Feature gilt erst als fertig, wenn ein Skript
   es im Emulator beweist (siehe [TESTING.md](TESTING.md)).
5. **Dokumentierte ABI.** Der Übergabevertrag zwischen Bootloader und Kernel ist in
   [ABI.md](ABI.md) festgeschrieben und versioniert.
