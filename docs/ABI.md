# ABI: Bootloader → Kernel

Dieses Dokument ist der verbindliche Übergabevertrag. Änderungen daran erfordern eine
neue `BootInfo`-Version (`rkos_common::VERSION`) und ein gemeinsames Update von
Bootloader und Kernel.

## 1. Register und CPU-Zustand beim Sprung

| Register / Zustand | Wert |
|---|---|
| `PC` | `e_entry` aus dem Kernel-ELF (`0x4020_0000` = `_start`) |
| `x0` | physische Adresse des `BootInfo` (64-bit, 8-byte aligned) |
| `SP` | undefiniert – der Kernel setzt sofort `__stack_top` |
| `CurrentEL` | **EL1** (Bootloader droppt bei EL2 per `eret` nach EL1) |
| `DAIF` | alle Interrupts maskiert (`msr daifset, #0xf`) |
| `SCTLR_EL1.M/C/I` | MMU-on-Default: Firmware-Zustand (M/C/I an); nach EL2-Drop: EL1-MMU aus, Kernel baut sie in `mmu::init`; `handoff-mmu-off` setzt M/C/I=0 |
| `VBAR_EL1` | undefiniert – `_start` installiert `rkos_vectors` |
| Caches | für Kernel-Image und `BootInfo` gereinigt (`dc civac`, `ic iallu`, `dsb isb`) |

Der Bootloader garantiert außerdem, dass das komplette Kernel-Image (alle `PT_LOAD`-
Segmente inkl. BSS-Bereich) unter seiner physischen Zieladresse allokiert und
beschreibbar ist.

## 2. `BootInfo`-Layout (`repr(C)`)

```rust
pub struct BootInfo {
    pub magic: u64,          // "RKOSBINF" = 0x524B_4F53_4249_4E46
    pub version: u16,        // aktuell 3 (v1/v2 werden abgelehnt)
    pub _reserved: u16,
    pub kernel_base: u64,    // physische Ladeadresse des Kernels
    pub kernel_size: u64,    // Größe des geladenen Images
    pub fdt_base: u64,       // physische DTB-Adresse (0 = keine)
    pub memory_map: MemoryMap,
    pub framebuffer: FrameBuffer,
    pub cmdline: [u8; 512],  // NUL-terminiert, ASCII
    pub cmdline_len: usize,
    // --- ab v3 ----------------------------------------------------------
    pub package_base: u64,   // physische Adresse des RKPK-Pakets (0 = keins)
    pub package_size: u64,   // Größe in Bytes (0 = keins)
}

pub struct MemoryMap {
    pub entries: [MemoryEntry; 128],
    pub count: usize,
    pub descriptor_size: usize,  // UEFI-Deskriptorgröße (Debug)
}

pub struct MemoryEntry {
    pub base: u64,
    pub len: u64,
    pub kind: MemoryKind,     // Conventional | BootServices | Reclaimable |
                              // Reserved | Kernel | Device | Bad
    pub attributes: u32,      // 0 = Memory-Map-Eintrag, 1 = MMIO
}

pub struct FrameBuffer {
    pub base: u64,            // physische Basis des GOP-Framebuffers
    pub size: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,          // in Pixeln
    pub pixel_format: u32,    // 0 = RGBX, 1 = BGRX
}
```

`BootInfo::is_valid()` akzeptiert nur `version == 3` (`MIN_VERSION=3`).
v1/v2 werden explizit abgelehnt; der Kernel darf damit keinen stillen
Fallback-Start machen, sondern meldet den inkompatiblen Handoff. `has_package()`
ist nur für v3 wahr und verlangt `package_base != 0 && package_size != 0`.

Prüfregeln im Kernel (`boot_info_ref`):

1. `x0 != 0`, 8-byte aligned, innerhalb `[RAM_BASE, ram_end)`.
2. Erst Magic lesen (`volatile`), dann `magic == 0x524B_4F53_4249_4E46`.
3. `version == 3` (v1/v2 werden mit deutlicher Meldung abgelehnt, kein stiller
   Start mit Fallback-Werten).
4. `memory_map.count <= 128`.
5. `package_base`/`package_size` müssen vollständig in `[RAM_BASE, ram_end)`
   liegen; sonst wird das Paket nicht gemountet.

Ist einer der Punkte verletzt (z. B. beim `-kernel`-Direktboot), läuft der Kernel mit
festen QEMU-virt-Annahmen weiter (PL011, ramfb, RAM-Erkennung über DTB/Fallback).

## 3. System-Paket (`system.rkos`, RKPK)

Der Bootloader liest **nur noch** `\EFI\BOOT\system.rkos` (RKPK, siehe
[docs/PACKAGE.md](PACKAGE.md)) über das Simple File System, kopiert den Blob
unverändert in Seiten unterhalb von `0x5000_0000`
(`AllocatePages(MaxAddress(0x4FFF_FFFF))`, `MemoryType::LOADER_DATA`, max.
16 MiB) und trägt `package_base`/`package_size` in das v3-`BootInfo` ein.

- Es gibt **keinen ustar-/`apps.rkos`-Fallback** mehr; alte Namen werden
  ignoriert.
- Fehlt `system.rkos` oder ist der Magic/Version falsch, bricht der Bootloader
  mit `[boot] bootloader: package missing` bzw. `package invalid` ab und startet
  das UEFI-Terminal (kein stiller Kernel-Start).
- Bei Erfolg: `[boot] bootloader: package @0x… size=0x… (RKP1)`.
- Der Kernel mountet das Paket read-only als `/`; erster Prozess ist
  `/system/start`. Die RKPK-Details (Header, 64-Byte-Einträge, CRC) stehen in
  `docs/PACKAGE.md` und werden vom Kernel/Paket-Modul geparst, nicht vom
  Bootloader.

## 4. Elf-Ladevorgang (Bootloader)

- Nur `ET_EXEC`, `EM_AARCH64` (183), little endian, `PT_LOAD`-Segmente.
- Zieladressen müssen in `[0x4020_0000, 0x4020_0000 + 32 MiB)` liegen und 4 KiB-aligned
  sein.
- `p_filesz <= p_memsz`; BSS (`p_memsz - p_filesz`) wird mit 0 gefüllt.
- Das gesamte Image wird in **einem** `AllocatePages(Address)`-Bereich reserviert.

## 5. Exception-Frame (`arch::vectors::ExceptionFrame`)

Bei jeder Exception sichert der Vektor x0–x30, `SP_EL0`, `ELR_EL1`, `SPSR_EL1`, `ESR_EL1`
und `FAR_EL1` in einem `repr(C)`-Frame und ruft
`exception_handler(&ExceptionFrame)` auf. Der Handler klassifiziert über `ESR_EL1.EC`
(SVC=0x15, IABT=0x20/0x21, DABT=0x24/0x25, SP-Alignment=0x26, PC-Alignment=0x22) und
gibt einen Register-Dump aus. Aktuell hält er danach an (`EXCEPTION: system halted.`).

## 6. Virtueller Adressraum (MMU)

| Fenster | Inhalt | Attribute |
|---|---|---|
| `0x0000_0000`–`0x0A00_0000` | MMIO (GIC, PL011, RTC, virtio, PCIe) | Device-nGnRnE, PXN/UXN |
| `0x4000_0000` + RAM | RAM, identity (TTBR0) | Normal WBWA, Kernel RWX |
| `0xFFFF_0000_0000_0000` + pa | High-Half (TTBR1) | teilt L2-Tabellen mit TTBR0 |

- 4 KiB Granule, 4 Level, 48-bit VA (`T0SZ = T1SZ = 16`), `IPS = 40`.
- `MAIR_EL1 = 0xff` (Index 0 = Normal WBWA, Index 1 = Device-nGnRnE).
- 2 MiB-Sections für RAM; Lazy-Split in 4 KiB-Pages bei `map_page`.
- RAM-Größe dynamisch: BootInfo-Memory-Map → DTB (`/memory/reg`) → Fallback 1 GiB.

## 7. Speicher-Ownership nach dem Boot

| Bereich | Eigentümer |
|---|---|
| `0x4020_0000`…`__kernel_end` | Kernel (Code, Daten, BSS) |
| Heap (`heap::HEAP_SIZE` = 20 MiB, `.bss`) | `rkos-kernel::heap` |
| Page-Table-Pool (512 KiB, `.bss`) | `arch::mmu` |
| ramfb-Backing (3 MiB, `.bss`) | `drivers::ramfb` |
| alles ab `__kernel_end` bis `ram_end()` | frei (Frame-Allocator geplant) |
| `BootInfo`-Seite (unter `0x5000_0000`) | Bootloader; der Kernel liest sie nur |
| Initramfs-Seiten (unter `0x5000_0000`) | Bootloader-Allokation, read-only benutzt |
| `0x5000_0000`–`0x5060_0000` App-Fenster | `rkos-modloader` (RWX, je App ein 1-MiB-Slot: terminal, sysinfo, files, gb, settings, nano) |

## 8. Persistente Datenplatte (`/disk`)

Der Desktop-Boot bindet nach MMU/Heap eine zweite virtio-blk-Platte als
FAT32-Dateisystem unter `/disk` ein. Der Datentraeger ist **nicht** Teil des
Boot-ABI: der Bootloader liest ihn nie, `BootInfo` bleibt v2. Die Auswahl
passiert im Kernel (`kernel/src/disk.rs`):

1. `VirtioBlk::init()` liefert Blockgeraete in Scan-Reihenfolge (jedes
   Transport wird nur einmal gebunden).
2. Sektor 0 lesen; nur FAT32 (`0x55AA` + `"FAT32"` im BPB) ist ein Kandidat.
3. Die FAT32-Wurzel nach dem 8.3-Verzeichniseintrag `EFI` scannen. Ein
   Geraet mit `/EFI` ist die Boot-ESP und wird uebersprungen.
4. Ein Geraet mit `VIRTIO_BLK_F_RO` (read-only) wird uebersprungen; der VFS
   hat noch keinen Read-only-Mount.
5. Das erste FAT32-Geraet **ohne** `/EFI` wird per
   `rkos_vfs::Vfs::mount_block` auf `/disk` gemountet.

Serilog im Erfolgsfall:

```text
disk: /dev/vdb 32 MiB FAT32 gemountet (N Dateien)
```

Ohne Datenplatte (oder bei read-only/kaputtem FAT):

```text
disk: keine Datenplatte, nur Initramfs/TmpFs
disk: /dev/vdb 32 MiB FAT32 mount fehlgeschlagen: ...
```

Der Fehlerpfad ist nicht fatal: `/disk` bleibt unmounted, Desktop und Shell
laufen weiter. Nur mit Feature `disk-selftest` (Test-Images!) schreibt der
Kernel `/disk/hello.txt` und liest die Datei zurueck; `scripts/disk-test.sh`
prueft anschliessend das Host-Image mit `mdir`/`mcopy`.

Die Shell sieht zusaetzlich das Initramfs read-only als `/`
(`rkos_terminal::ReadOnlyFs`); das ist kein Mount im VFS, sondern eine zweite,
nur lesende Sicht fuer `ls`/`cat`/`cd` im Terminal. Nach erfolgreichem Mount
wird `/disk` als schreibbarer `MountFs` in die Shell-Mount-Tabelle gehaengt
(Serilog: `disk: /disk als Mount in der Shell (rw)`); Lookup-Reihenfolge ist
Mounts (laengster Prefix) -> Initramfs -> RamFS. Das geladene `terminal.elf`
erhaelt dieselbe Tabelle ueber den ABI-v2-`set_data`-Payload (`RKOSMNT1`,
40 Bytes: Initramfs-Zeiger/-Laenge + Mount-Tabellenzeiger/-Laenge).
