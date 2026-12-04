# Komponentenstruktur

Grundsatz: **eine Verantwortung pro Komponente**, klare Abhängigkeitsrichtung
(nach unten), jede Komponente einzeln testbar.

## Zielstruktur

```
crates/
├── log/           rkos-log        Log-Senke (einmal vom Kernel installiert)
├── common/        rkos-common     ABI: BootInfo, MemoryMap, FrameBuffer, MMIO-Helfer
├── arch/          rkos-arch       CPU: EL, DAIF, Systemregister, Timer, FDT, Exception-Vektoren
├── mm/            rkos-mm         Speicher: 4-Level-MMU, Page-Tables, Heap, RAM-Erkennung
├── drivers/       rkos-drivers    Geräte: PL011, fw_cfg, ramfb, virtio-mmio/input, Cache-Ops
├── terminal/      rkos-terminal   Text: TextIo, Line-Editor, Shell, RAMFS, fetch
├── gfx/           rkos-gfx        Grafik: Framebuffer, 2D-Primitive, Font, Bitmaps
├── de/            rkos-de         Desktop: Window-Manager, Taskbar, Launcher
├── app-abi/       rkos-app-abi    Stabile C-ABI Kernel <-> ELF-App (no_std)
├── apps/rt/       rkos-app-rt     ABI-Adapter, Bump-Allocator, export_app!
├── apps/terminal/ rkos-app-terminal  Terminal-App (lib + terminal.elf)
├── apps/sysinfo/  rkos-app-sysinfo   Sysinfo-App  (lib + sysinfo.elf)
├── apps/files/    rkos-app-files     Dateien-App  (lib + files.elf)
├── initramfs/     rkos-initramfs  ustar-Reader (Kernel) + Host-Writer
├── modloader/     rkos-modloader  ELF-Parser, App-Fenster-Loader, LoadedApp
├── kernel/        rkos-kernel     Klebstoff: kernel_main, Konsolen, Desktop-Loop, Selbsttests
├── kernel-boot/   rkos-kernel-boot Startstub, Linker-Layout, Panic-Handler
└── bootloader/    rkos-bootloader UEFI: Boot-Menü, ELF-Loader, Handover
```

## Abhängigkeitsregeln

```
bootloader ──► common, terminal                 (kein Kernel-Code!)
kernel-boot ─► kernel
kernel ──────► log, arch, mm, drivers, common, terminal, gfx, de,
                app-abi, initramfs, modloader, apps/*
de ──────────► gfx, terminal
apps/* ──────► de, gfx, terminal, app-abi (Bin: + app-rt)
app-rt ──────► de, gfx, terminal, app-abi
modloader ───► de, gfx, terminal, app-abi, mm (nur aarch64)
initramfs ───► (nichts)
gfx ─────────► (nichts)
terminal ────► common
drivers ─────► log, arch, mm, common, gfx, terminal
mm ──────────► log, arch, common
arch ────────► log, common
log ─────────► (nichts)
common ──────► (nichts)
```

- **Keine Zyklen.** Eine Komponente darf nur auf ihre Vorgänger zugreifen.
- **`no_std` + `alloc`** überall außer Tests/Beispielen.
- **Kein MMIO außerhalb von `drivers`.** Kein Systemregister außerhalb von `arch`.
- **Kein `unsafe` außerhalb von `arch`, `mm`, `drivers`** (und dort dokumentiert mit
  `// SAFETY:`).

## Wieso das wichtig ist

| Problem ohne Aufteilung | Lösung durch Komponenten |
|---|---|
| Kernel-Änderung bricht Grafik/Shell mit | getrennte Crates, unabhängig testbar |
| Host-Tests unmöglich (MMIO) | `gfx`, `de`, `terminal` sind plattformfrei |
| Bootloader zieht Kernel-Wissen | Bootloader kennt nur `BootInfo` (ABI) |
| Treiber verstreut | jeder Treiber eine Datei in `drivers`, ein API-Modul |

## Migrationsstand

**Abgeschlossen:** `log`, `arch`, `mm` und `drivers` sind eigene Crates unter `crates/`.
Der Kernel (`crates/kernel/kernel`) enthält nur noch Klebstoff: `kernel_main`,
Konsolen-Backends (`console`, `fbcon`, `console_dual`), `desktop`, `gfx_demo` und die
Selbsttests. Logging läuft einheitlich über `rkos-log` (der Kernel installiert den
PL011-UART als Writer).

**Nächste Schritte:** Selbsttests aus `lib.rs` in `selftest.rs` ziehen, `gfx_demo` in
ein eigenes Crate oder `apps/` verschieben, Syscall-/Userland-Crates (Phase 4).

**App-Binaries (ab 0.2.0):** Die drei Desktop-Apps liegen als eigene Crates
unter `crates/apps/`. Jedes Crate baut eine `rlib` (Kernel-Fallback) und ein
freestanding `ET_EXEC`-Binary (`terminal.elf`, `sysinfo.elf`, `files.elf`), das
im ustar-Initramfs `apps.rkos` liegt und vom Bootloader unter `BootInfo v2`
übergeben wird. `rkos-de` enthält nur noch den Window-Manager; die Apps werden
über `rkos-modloader::LoadedApp` (ABI `rkos-app-abi`) eingebunden.
