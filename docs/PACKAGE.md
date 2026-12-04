# rkos System-Paket (RKPK)

Status: **verbindlich**. Ersetzt das bisherige ustar-„initramfs" (Linux-Konzept).
rkos bringt sein eigenes, simples Paketformat mit: `system.rkos`.

## 1. Warum ein eigenes Format

- kein ustar/tar, keine Linux-Konventionen (`init`, `initramfs`, `/bin/sh`)
- ein einziges, versioniertes Format für Boot- und Laufzeitpakete
- direkt im Bootloader ladbar (ein Blob), ohne Parser-Abhängigkeiten
- bewusst klein: Namens-, Typ- und Offset-Tabelle + Datenblock

## 2. Dateiaufbau

```
Offset  Größe  Feld
0       4      magic       "RKP1"
4       2      version     u16 (1)
6       2      flags       u16 (Bit0: signiert – reserviert)
8       4      entry_count u32
12      4      data_off    u32   (Start der Daten, 16-Byte-aligned)
16      4      data_len    u32   (Gesamtgröße der Daten)
20      4      crc32       u32   (CRC32 über alles ab Offset 24)
24      ...    reserviert  (bis data_off)
data_off ...   Nutzdaten (Einträge, 16-Byte-aligned gepackt)
```

Eintragstabelle (je 32 Byte, direkt nach dem Header, `entry_count` Stück):

```
name[48]       ASCII, 0-terminiert, absolute Pfade wie /system/start
type          u8   0=file, 1=dir, 2=symlink (reserviert)
flags         u8   Bit0=executable, Bit1=read-only
data_offset   u32  relativ zu data_off
data_size     u32
```

## 3. Namenskonventionen (rkos, nicht Linux)

| Pfad | Bedeutung |
|---|---|
| `/system/start` | erster Prozess (EL0), ersetzt `/init` |
| `/system/` | Systemprogramme (Desktop, Shell) |
| `/apps/` | Anwendungen (Terminal, Editor, Settings, …) |
| `/modules/` | Kernel-Module (`fat32.ko`, …) |
| `/etc/` | Konfiguration (Default-Configs) |
| `/etc/wallpapers/` | Beispiel-Hintergrundbilder (PNG/JPEG, < 200 KiB) |

ROMs (`*.gb`), das Doom-WAD und BusyBox sind **nicht** Teil des Pakets: sie
liegen auf der beschreibbaren FAT32-Datenplatte unter `/disk/roms` bzw.
`/disk/bin/busybox` und werden mit `scripts/populate-data-disk.sh <disk.img>`
dorthin kopiert (VM-Bundles bringen die so bestueckte Platte mit). Weder ROMs
noch Build-Images liegen im Repo: eigene Game-Boy-ROMs nach `roms/` legen,
`freedoom1.wad` von <https://freedoom.github.io/> holen (siehe
[DOOM.md](DOOM.md)), `dist/*.img`/`dist/*.zip` werden lokal gebaut. Einzige
eingecheckte ROM ist `crates/gb/testdata/dmg-acid2.gb` (MIT). Die
Testbinaries `hello`, `std-hello.elf` und `syscall-hello` werden nur noch als
Build-/Testartefakte erzeugt, nicht mehr paketiert.

Kein `/bin`, kein `/sbin`, kein `/init`, kein `initramfs`-Begriff in Code oder
Doku. Bestehende Linux-ABI-Kompatibilität (BusyBox) bleibt eine **optionale
Kompatibilitätsschicht** (`/compat/linux/...`), kein Kernbestandteil.

## 4. Build & Load

- `crates/pkg` (`rkos-pkg`): `Pkg::build(entries) -> Vec<u8>`,
  `Pkg::open(bytes) -> Result<Pkg, PkgError>`, `lookup(path)`, `list(dir)`,
  `is_dir(path)`, `entry(path)`.
- `scripts/build-apps.sh` baut `build/apps/system.rkos` (statt `apps.rkos`).
- Bootloader lädt `\EFI\BOOT\system.rkos` als Blob und übergibt
  `package_base`/`package_size` in `BootInfo` (v3).
- Kernel mountet das Paket als Wurzel (`/`), read-only; Module werden aus
  `/modules/*.ko` geladen, der erste Prozess ist `/system/start`.

## 5. Kompatibilität / Migration

| Alt | Neu |
|---|---|
| `apps.rkos` (ustar) | `system.rkos` (RKPK) |
| `BootInfo.initramfs_base/size` | `BootInfo.package_base/size` (v3, alte Felder entfallen) |
| `/init` | `/system/start` |
| `rkos-initramfs` | `rkos-pkg` (der alte Builder wird entfernt) |
| Dashboard-Texte „Initramfs" | „System-Paket" |

Die Linux-ABI (Syscalls/ELF) bleibt unverändert für kompatible Binaries; sie
ist eine Schicht **über** dem rkos-System, kein Bestandteil des Paketformats.

## 6. Tests

1. Roundtrip: bauen → öffnen → alle Einträge, Größen, Flags identisch.
2. Pfad-Lookup, Verzeichnisliste, fehlende Pfade (`ENOENT`).
3. Kaputte Pakete: falscher Magic, abgeschnittene Tabelle, CRC-Fehler.
4. Boot: Bootloader lädt `system.rkos`, Kernel mountet `/` und startet
   `/system/start`.
5. `scripts/package-test.sh` als Regression.

## 7. Implementierungshinweis (Entry-Groesse)

Die Spezifikation nennt `name[48]` **und** „32-Byte-Eintraege“; das ist mit
48+1+1+4+4 = 58 Byte nicht darstellbar. `rkos-pkg` verwendet deshalb
**64-Byte-Eintraege** (48-Byte-Name, 32-Byte-aligned; Felder wie oben). Das ist
die kleinste 32-Byte-aligned Groesse, die die dokumentierten absoluten Pfade
(z. B. `/compat/linux/bin/busybox`) aufnimmt. `ENTRY_SIZE` ist in
`crates/pkg` zentral definiert.

## 8. Anwendungspakete und `rkpkg`

`system.rkos` bleibt der namenlose System-Blob. Zusaetzlich koennen
**Anwendungspakete** (`.rkpk`) auf der FAT-Datenplatte installiert werden. Sie
sind ebenfalls RKPK-Container (Magic `RKP1`), tragen aber ein `/MANIFEST` mit
Name, Version, Einstiegspunkt, optionalem Icon und SHA-256 ueber die Nutzlast.
Der Installer entpackt nach `/disk/apps/<name>/` und fuehrt die Registry
`/disk/pkg/db.tsv`.

Format, Kommandos (`rkpkg install|list|info|remove`), Registry, Grenzen und
Tests: **[RKPKG.md](RKPKG.md)**.
