# rkos Boot-Kette

Status: **verbindlich**. Änderungen an Bootloader oder Handoff aktualisieren
dieses Dokument im selben Commit.

```
UEFI-Firmware (EDK2)
   -> \EFI\BOOT\BOOTAA64.EFI   (rkos-bootloader)
        Bootmenü (5 s, Default k), UEFI-Terminal als Fallback (t)
        lädt rkos-kernel.elf und system.rkos (RKPK)
        BootInfo v3 aufbauen
        Cache-Clean, ExitBootServices
        Low-RAM-Trampoline + MMU-on-Handoff
        EL2 -> EL1 Drop (falls der Gast auf EL2 startet)
   -> kernel.elf @ 0x4020_0000 (EL1)
```

Der Bootloader ist bewusst **UI-frei**: keine Splash-, DE-, Theme- oder
GFX-Logik, kein Zeichnen. Er zeigt nur das UEFI-Textmenü, lädt Kernel +
System-Paket und übergibt BootInfo. Alles Sichtbare zeichnet später der
Userland-DE-Prozess (`docs/STRUCTURE.md`).

## 1. Bootloader (`crates/bootloader`)

- UEFI-Konsole (`console.rs`), Bootmenü (5 s, Standard `k` = Kernel,
  `t` = UEFI-Terminal), Anzeige `System-Paket: \EFI\BOOT\system.rkos`.
- Kernel-ELF-Loader (`kernel.rs`): liest `\EFI\BOOT\rkos-kernel.elf`, prüft
  ELF64/AArch64/ET_EXEC/PT_LOAD und allokiert jedes Segment an seiner
  physischen Adresse:
  - Text (`PF_X`) als `LOADER_CODE` (sonst NX auf EDK2/AArch64),
  - `.data`/`.bss` als `LOADER_DATA`,
  - BSS wird mit 0 gefüllt.
- **RKPK-Paket**: liest ausschließlich `\EFI\BOOT\system.rkos`, prüft Magic
  `RKP1` und Version 1, max. 16 MiB, kopiert den Blob **unverändert** in
  reservierte Seiten unterhalb `0x5000_0000`. Der Bootloader parst keine
  Einträge; das macht der Kernel (`crates/pkg`).
- Fehlt oder bricht das Paket: klare Meldung, **kein** Kernel-Start, Rückfall
  ins UEFI-Terminal. Es gibt keinen ustar-/`apps.rkos`-Fallback.
- Logs (direkte PL011-Ausgabe über `bootlog.rs`, zusätzlich UEFI-Konsole):
  - `[boot] bootloader: package @0x… size=0x… (RKP1)`
  - `[boot] bootloader: package missing (\EFI\BOOT\system.rkos)`
  - `[boot] bootloader: package invalid …`
  - `[boot] bootloader: sysreg el=…`, `el=2 -> dropping to EL1`,
    `trampoline … mode=mmu-on (default)`, `jump via trampoline …`

## 2. BootInfo v3 (`crates/common/src/bootinfo.rs`)

```rust
pub struct BootInfo {
    pub magic: u64,                 // "RKOSBINF"
    pub version: u16,               // 3
    pub _reserved: u16,
    pub kernel_base: u64,
    pub kernel_size: u64,
    pub fdt_base: u64,
    pub memory_map: MemoryMap,
    pub framebuffer: FrameBuffer,
    pub cmdline: [u8; 512],
    pub cmdline_len: usize,
    pub package_base: u64,          // physische Adresse des RKPK-Blobs
    pub package_size: u64,          // Größe in Bytes
}
```

- `VERSION = 3`, `MIN_VERSION = 3`; v1/v2 werden vom Kernel mit deutlicher
  Meldung abgelehnt (`Handoff::Unsupported` → `arch::halt()`), kein stiller
  Fallback-Start.
- `has_package()` ersetzt `has_initramfs()` und verlangt `package_base != 0 &&
  package_size != 0`.
- Das Paket liegt vollständig in `[RAM_BASE, ram_end)`; der Kernel mountet es
  read-only als `/` und startet `/system/start`.

## 3. Handoff-Details

1. Cache-Clean (`dc civac`, `dsb sy`, `ic iallu`, `isb`) für Kernel, Paket,
   BootInfo und Trampoline.
2. `ExitBootServices` roh über die BootServices-Tabelle: Map-Puffer vorab
   allokiert, `GetMemoryMap` + `ExitBootServices`, bis zu 3 Versuche mit
   frischem Map-Key. Status wird geloggt; bei dauerhaftem Fehler Rückfall ins
   UEFI-Terminal statt Sprung.
3. **Low-RAM-Trampoline** (`0x40F0_0000` bzw. erste freie 1-MiB-Position oberhalb
   des Kernels, Kandidaten < 2 GiB, 1-MiB-Schritte): Der Stub wird in eine Seite kopiert,
   BootInfo-/Entry-Slots werden gepatcht, D-Cache/`ic iallu` folgen. Der Sprung
   geht auf die physische Low-RAM-Adresse; damit hängt der MMU-off-Fetch nicht
   vom hoch geladenen UEFI-Image ab (UTM/HVF: Image-Base kann bei ~5 GiB
   liegen).
4. **MMU-on (Default)**: Bei einem EL1-Start lässt der Stub die Firmware-MMU
   an, schreibt `'K'` an die PL011 und springt zum Kernel. Der Kernel übernimmt
   die aktive Identity-Map und ersetzt in `mmu::init` TTBR0/TTBR1/TCR/MAIR; die
   MMU wird nie abgeschaltet. Das ist auf Apple HVF/UTM nötig. Nach einem
   EL2-Drop (Schritt 5) startet EL1 dagegen ohne eigene MMU; der Kernel baut
   sie in `mmu::init` neu auf und schaltet sie dort ein.
   - Debug-Fallback `--features handoff-mmu-off`: Stub setzt DAIF, schaltet
     MMU/Caches aus und springt (nur EL1-Debug, `'J'`-Marker).
5. **EL2→EL1-Drop** (wenn `CurrentEL == 2`, z. B. UTM/QEMU mit
   `virtualization=on`): `HCR_EL2.RW=1`, `IMO/FMO/AMO=1`, `TGE=0`, `TVM=0`,
   `CPACR_EL1.FPEN=0b11`, `CNTHCTL_EL2.EL1PCTEN|EL1PCEN=1`,
   `SCTLR_EL1.M/C/I=0` (EL1 startet ohne eigene MMU; der Kernel baut sie in
   `mmu::init`), `SPSR_EL2=0x3c5` (EL1h, DAIF maskiert), `SP_EL1=0`,
   `ELR_EL2` = Low-RAM-EL1-Resume, `eret`. Danach `'K'` + `br x1`.
6. Übergabe: `x0 = BootInfo` (physisch), `x1 = Kernel-Entry`, `CurrentEL=EL1`,
   DAIF maskiert, Caches für Kernel/Paket/BootInfo bereinigt.

## 4. Fehlerfälle

| Fall | Verhalten |
|---|---|
| Kernel fehlt / ELF ungültig | Meldung + UEFI-Terminal |
| Kernel-Speicher nicht verfügbar | Meldung + UEFI-Terminal |
| Paket fehlt | `package missing` + UEFI-Terminal (kein Kernel-Start) |
| Paket kein `RKP1` / Version ≠ 1 | `package invalid` + UEFI-Terminal |
| Paket > 16 MiB | `package too large` + UEFI-Terminal |
| Paket-Allokation fehlgeschlagen | `package allocate FAILED` + UEFI-Terminal |
| Trampoline-Allokation fehlgeschlagen | Meldung + UEFI-Terminal |
| `ExitBootServices` scheitert | 3 Versuche, dann UEFI-Terminal |
| BootInfo v1/v2 | Kernel: Meldung + `halt` (kein stiller Start) |
| kein GOP-Framebuffer | BootInfo.framebuffer = 0, Kernel nutzt UART |

## 5. Tests

- `scripts/handover-test.sh`: voller Pfad mit `build/apps/system.rkos`
  (Kernel-Banner, Prompt, `version` → `rkos 0.2.0 (kernel)`). Ist kein Paket
  vorhanden, prüft das Skript stattdessen `package missing` + UEFI-Terminal.
- `scripts/build-esp.sh … none` + `scripts/qemu-test.sh --expect "package missing"`
  (Paket fehlt → UEFI-Terminal).
- `scripts/package-test.sh` (RKPK-Roundtrip/CRC/Lookup).
- `scripts/handover-test.sh --virt` (QEMU `-machine virt,virtualization=on`);
  die lokale EDK2-pflash-Boot bleibt allerdings EL1. Der echte EL2-Pfad wird
  auf UTM/macOS bzw. mit einem `-kernel`-EL2-Test geprüft.
- `scripts/check-layering.sh` (Bootpfad frei von UI/Theme/DE).

## 6. Besitzer

Boots (`uefi-boot`). Verwandt: `docs/PACKAGE.md`, `docs/KERNEL.md`,
`docs/STRUCTURE.md`.
