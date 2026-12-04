# rkos VFS & Dateisysteme

Status: **verbindlich**. Der Kernel enthaelt nur den **Rahmen**; konkrete
Dateisystem-Treiber sind Module (`fat32.ko`), das System Image ist ein
**RKPK-Paket** (`docs/PACKAGE.md`). Aenderungen an VFS, FAT-Modul oder
`rkos-config` aktualisieren dieses Dokument im selben Commit.

## 1. Namespace

| Pfad | Backing | Schreibbar | Persistent |
|---|---|---|---|
| `/` | `system.rkos` (RKPK, read-only) + TmpFs-Upper via `OverlayFs` | ja, Copy-up nach RAM | Paket |
| `/system` | Paket | ja (Overlay) | nein |
| `/apps` | Paket | ja (Overlay) | nein |
| `/modules` | Paket (`*.ko`) | ja (Overlay) | nein |
| `/etc` | Paket | ja (Overlay) | nein |
| `/dev` | `DevFs` | Geraete-Semantik | — |
| `/tmp`, `/run` | `TmpFs` | ja | nein (RAM) |
| `/disk` | FAT32-Modul auf virtio-blk | ja | ja |
| `/compat` | optionaler Paketinhalt (Linux-ABI) | ja (Overlay) | nein |

`/system/start` ist der erste EL0-Prozess; es gibt kein `/init` und kein
`/bin`. Schreibzugriffe auf Paketpfade kopieren die Datei per Copy-up in die
Upper-TmpFs; Loeschen legt einen Whiteout an, das Paket bleibt unveraendert.
Der laengste Mount-Prefix gewinnt (`/tmp/x` → `/tmp`, `/disk/a` → `/disk`).

## 2. Kernel-Rahmen (`crates/vfs`)

- `Vfs`:
  - `new()` (Default-Mounts `/tmp`, `/run`, `/dev`), `empty()`;
  - `from_pkg(pkg)` / `mount_pkg(pkg)` (Wurzel-Overlay), `mount(path, fs)`;
  - `mount_tmpfs[_at]`, `mount_devfs[_at]`, `mount_ramfs`;
  - `register_fs(name, &'static FsOps)`, `unregister_fs`,
    `mount_module(path, name)`, `mount_disk_module("fat32")`;
  - `unmount(id)`, `mount_points`, `mount_id`;
  - `open*/read/readdir/stat/list/read_file/write_file/create/mkdir/rename/
    remove/fsync`, `set_console`, `set_framebuffer`, `set_input`, `set_rtc`.
    `read_file` liest bis zur `stat`-Groesse in einer Schleife; ein vorzeitiges
    `0` wird zu `EIO` statt zu stillen Nullbytes.
- `Fs`-Trait: `lookup/read/readdir/stat/kind/entries`; optionale Schreibmethoden
  `write/truncate/create/mkdir/unlink/rename/fsync/is_writable` (Default `EROFS`).
- Implementierungen: `RamFs`, `TmpFs`, `OverlayFs`, `PkgFs` (RKPK, read-only),
  `ModuleFs` (Adapter fuer Modul-`FsOps`), `DevFs`.
- `ModuleFs` uebersetzt Modulpfade ↔ Inodes und oeffnet pro Operation ein
  Modul-Handle; `FsOps` bleibt frei von VFS-Typen.
- `FileTable` (`FileTableState`): fds, `dup`/`dup2`, `pipe`, `readdir`,
  `ioctl`, `memfd_create`, `ftruncate`, `mmap`, `socket`, `socketpair`,
  `bind`/`listen`/`accept`/`connect`, `sendmsg`/`recvmsg` (`SCM_RIGHTS`),
  `fsync`/`fdatasync` und `mkdir` (Trait in `crates/linux-abi/src/traits.rs`).
  `File::poll` liefert Readiness; `ppoll`-Timeouts behandelt die
  Syscall-Schicht.
- **Flush-Semantik:** `Vfs::mkdir`/`remove`/`rename` flushen die
  Metadatenänderung sofort über `fsync(root)` des Backing-FS
  (`flush_metadata`); ein frisch angelegtes Verzeichnis wäre sonst nur im
  Write-back-Cache. `close(fd)` flusht die Datei vor dem Entfernen aus der
  Tabelle (Fehler werden geschluckt, `close` schlägt nie deswegen fehl);
  `fsync(fd)`/`fdatasync(fd)` flushen explizit. rkos trennt Daten- und
  Metadaten-Flush nicht – beide Syscalls nehmen denselben Handler.
- `memfd`: max. 4 MiB pro Datei; das Backing kommt lazy aus einer **dedizierten
  12-MiB-Shm-Arena ausserhalb des Kernel-Heaps** (12 MiB BSS, Bump-Allocator,
  page-aligned). `resize` belegt nur fehlende Kapazitaet; bei Erschoepfung
  `ENOMEM` statt Heap-OOM/Halt. `mmap` gibt `MmapInfo { phys, len }` fuer
  memfds und `/dev/fb0`; regulaere Dateien sind nicht mmapbar.
- Sockets: AF_UNIX `SOCK_STREAM/DGRAM/SEQPACKET`; `bind`/`connect` nutzen eine
  In-Memory-Pfadtabelle, `accept` eine Backlog-Queue. Fds in `SCM_RIGHTS`
  werden als Deskriptor-Klone in die Empfaengertabelle installiert; zu viele
  Fds setzen `MSG_CTRUNC`.

## 3. Geraete (`/dev`)

| Knoten | Verhalten |
|---|---|
| `/dev/console`, `/dev/tty` | TTY/Console, Termios-ioctls, fds 0-2 |
| `/dev/null` | Read = EOF, Write verworfen |
| `/dev/fb0` | `read` = `FramebufferInfo` (32 B); `mmap`; `RKIO_FB_INFO`, `RKIO_FB_MODE_GET`, `RKIO_FB_MODE_SET`, `RKIO_FB_FLUSH` |
| `/dev/input0` | 8-Byte-Input-Records, nonblocking `EAGAIN`, `poll(POLLIN)` |
| `/dev/rtc` | 8-Byte-UTC (`RtcTime`) |
| `/dev/kmsg` | Textzeilen `epoch_ms level subsystem message`, Cursor pro FD, `poll`, `RKIO_LOG_CLEAR/WRITE` |

Provider werden vom Kernel ueber `Vfs::set_framebuffer/set_input/set_rtc`
installiert; fehlt ein Provider, liefert `open` `ENODEV`. Der VFS interpretiert
keine Eingabe-, Fenster- oder UI-Politik.

## 4. FAT-Modul (`fat32.ko`)

- Crate: `crates/modules/fat32` (`rkos-fs-fat32`), Ziel `aarch64-unknown-none`.
- Build: `crates/modules/fat32/build-module.sh` → `build/modules/fat32.ko`
  (ET_REL, AArch64, Symbol `rkos_module_header`, ABI 1).
- Laden: `module-loader` liest `/modules/fat32.ko` aus dem RKPK-Paket; der
  Kernel ruft `KernelApi.register_fs` auf. Log:
  `module: /modules/fat32.ko geladen (ABI 1, Name "fat32", …)`.
- Init: Modul oeffnet `disk0` ueber `KernelApi.block` (`BlockApi`,
  512-Byte-Sektoren) und registriert `FsOps` als `fat32`.
- Mount: `vfs.mount_disk_module("fat32")` → `/disk` (persistent); Log:
  `vfs: /disk gemountet (fat32)`.
- Ohne Modul/Paket/`disk0`: kein `/disk`, Boot laeuft mit Paket/TmpFs weiter.
- Der VFS-Rahmen enthaelt **keinen** FAT-Code und keine `BlockDevice`-FAT-Logik.
- FAT32 unterstuetzt BPB, Cluster-Ketten, 8.3/LFN, Anlegen/Loeschen/Umbenennen,
  Cluster-Allokation und Write-back-Cache; nicht FAT12/16, exFAT, Zeitstempel
  oder FSInfo-Freizaehler.
- Persistenz: Der 128-KiB-Write-back-Cache wird durch `fsync` (Syscall 82/83),
  `close` und die Metadaten-Flushes von `mkdir`/`remove`/`rename` in den
  Datenträger geschrieben. Ein App-seitiger Scratch-Flush ist nicht nötig.

## 5. Konfiguration

- `rkos-config` (keine Abhaengigkeiten): `Settings` mit Theme, Akzent, Offset,
  24h, Sekunden, Datum, `display_width`/`display_height`; Format `key=value`,
  max. 4 KiB.
- Pfade: `/disk/rkos/settings.conf` → Fallback `/etc/rkos/settings.conf`.
- Gelesen und angewendet wird im **Userland** (DE, Settings-App), nicht im
  Kernel. Der Kernel stellt nur VFS/Zeit/Geraete bereit; Display-Aufloesung
  wird vom Userland ueber die Display-Schnittstelle gesetzt.
- Die Settings-App nutzt dieselbe `rkos_config::Settings`; kein zweiter Parser
  oder Defaults.

## 6. Tests

| Test | prueft | Stand |
|---|---|---|
| `crates/vfs` | Mounts, Overlay, `PkgFs`, `ModuleFs`, FileTable, memfd/mmap/Shm-Arena, Sockets, Devices, kmsg | 80 gruen |
| `crates/pkg` | RKPK-Roundtrip, Lookup, CRC/Fehler | 11 gruen |
| `crates/modules/fat32` | FAT-Lesen/Schreiben/LFN/Cluster/Remount | 13 gruen |
| `scripts/package-test.sh` | Paket bauen/pruefen/CRC-Fehler | gruen |
| `scripts/disk-test.sh` | `/disk` ueber Modul + Persistenz | Skript vorhanden; QEMU-Lauf abhaengig vom Modul-/Shell-Stand |
| `crates/syscalls` | Syscall-Weiterleitung inkl. memfd/socket/ioctl/Short-Reads | 67 gruen |

## 7. Grenzen

- Kein FUSE, kein exFAT, kein Netzwerk-Dateisystem.
- memfd max. 4 MiB; `mmap` nur memfd und `/dev/fb0`.
- AF_UNIX-Sockets sind In-Memory; keine Socket-Dateien im Namespace, keine
  Credentials/Rechtepruefung.
- `/compat` ist nur vorhanden, wenn das Paket es enthaelt; Linux-ABI bleibt
  eine optionale Schicht.
- `/dev/input0` und `/dev/rtc` liefern `ENODEV`, solange der Kernel keinen
  Provider installiert.

## 8. Besitzer

Archive (`vfs`) fuer VFS, FAT-Modul und `rkos-config`; Vulcan (`kernel-core`)
fuer Mount-Rahmen und Module-Loader.
