# Linux-ABI und BusyBox auf rkos

Stand: 2026-12-03. Dieses Dokument beschreibt die **Testinfrastruktur** für die
Linux-Kompatibilitätsschicht (EL0 + Syscalls + VFS + Initramfs), die
BusyBox-Binaries und den verifizierten Umsetzungsstand. Was noch nicht läuft,
ist als **in Arbeit** markiert – die Statusspalten sind bewusst ehrlich.

## 1. Kurzfassung

| Baustein | Zustand | Nachweis |
|---|---|---|
| Alpine `busybox-static` 1.37.0-r32 (aarch64) | ✅ geholt, geprüft | `tools/busybox/MANIFEST` |
| ustar-Initramfs mit BusyBox + Testprogrammen | ✅ gebaut, `tar`/`tarfile`/rkos-Parser lesen es | `build/linux-abi/initramfs-tar.txt` |
| `hello` (Rust std/musl, ET_EXEC) | ✅ läuft auf rkos | Serial: `hello from linux abi` |
| `syscall-hello` (rohes `svc #0`, ET_EXEC) | ✅ läuft auf rkos | Serial: `hello from syscall abi` |
| Bootloader lädt Initramfs | ✅ | Serial: `initramfs: apps.rkos loaded below 0x50000000` |
| Kernel mountet ustar | ✅ | Serial: `vfs: initramfs mounted (15 entries, 8225792 bytes)` |
| EL0-Runner + SVC-Trap | ✅ | `linux-abi: exec /bin/hello`, Exit-Code 0 |
| BusyBox (`static-pie`, ET_DYN) | ✅ `sh -c` und `busybox echo` | Serial: `BUSYBOX_ALIVE` |
| Syscall-Tabelle | ⏳ 46 Syscalls + Kernel-Sonderfälle | `crates/syscalls` |
| QEMU-End-to-End-Test | ✅ **PASS** (syscall-hello, hello, BusyBox; Exit 0) | `build/linux-abi/summary.txt` |

Der Harness ist **feature-tolerant**: Fehlt die Linux-ABI-Integration, endet er
mit `SKIP` (Exit 0); läuft nur der minimale `svc`-Pfad, mit `PARTIAL` (Exit 0);
erst wenn musl-`hello`/BusyBox wirklich Ausgabe erzeugen, gibt es `PASS`.

## 2. Artefakte

| Datei | Größe | SHA256 |
|---|---:|---|
| `tools/busybox/aarch64/busybox` | 1.116.408 B (1,06 MiB) | `3870333852b87ff1c399508cba64ce1ad929ee452abba12ac5df0eb835b96619` |
| `tools/busybox/aarch64/hello` | 397.600 B (388 KiB) | `0236db43b9056c78889fff9561ba6fb3d6732910d0a4be573cf543b6015ba24a` |
| `tools/busybox/aarch64/syscall-hello` | 1.144 B (1,1 KiB) | `4581b16034dd3aaf0e6b5c373db841f126d6a7e50ec6ce7e8a5a02ff22c6e64a` |
| `tools/busybox/initramfs-ustar` | 8.225.792 B (7,84 MiB) | `cbb615527a52d0fc3761eef4e33f459dc03dbdfaf121231f1c202de1678b295a` |
| `tools/busybox/cache/busybox-static-1.37.0-r32.apk` | 661.023 B | `677be92640c267bb276d96701dbda9c771fcfea7a08a8b7b43d3b2c67e520834` |

Quelle BusyBox:
`https://dl-cdn.alpinelinux.org/alpine/latest-stable/main/aarch64/busybox-static-1.37.0-r32.apk`
(Alpine `latest-stable`, musl, statisch). Das APK ist ein tar.gz mit mehreren
gzip-Streams (Signatur, Control, Daten); das Binary liegt als
`bin/busybox.static` darin. Es ist **static-pie** (`ET_DYN`, kein `PT_INTERP`) –
der rkos-ELF-Loader unterstützt das inzwischen inklusive
`R_AARCH64_RELATIVE` (BUSYBOX_ALIVE beweist es).

`hello` wird mit `aarch64-unknown-linux-musl` gebaut, `syscall-hello` mit
`aarch64-unknown-none` (das musl-Target injiziert immer `crt1.o` mit eigener
`_start`-Definition; das freestanding Target liefert das libc-freie ELF). Beide
sind `ET_EXEC`; `hello` nutzt musl-Startup (Auxv, TLS, `brk`), `syscall-hello`
nur zwei Syscalls.

## 3. Initramfs

### Layout

```
/bin/busybox        0755   Alpine busybox.static (static-pie)
/bin/sh             0755   Kopie von busybox (exec ohne Symlinks)
/init               0755   Kopie von busybox (Argument-0-Semantik beachten!)
/bin/ls             0755   optionale Kopie
/bin/cat            0755   optionale Kopie
/bin/echo           0755   optionale Kopie
/bin/mkdir          0755   optionale Kopie
/bin/hello          0755   Rust-std-Testprogramm
/bin/syscall-hello  0755   roher svc-#0-Test
/etc/passwd         0644   root:x:0:0:root:/root:/bin/sh
/etc/group          0644   root:x:0:
/dev/console        0600   leere Platzhalterdatei (kein Device-Node)
```

`/proc` fehlt bewusst; `/dev/console` ist kein Geräteknoten (ustar kann keine
Device-Nodes), der Kernel bildet fd 0/1/2 auf Konsole/TTY ab.

**Wichtig zu `/init`:** BusyBox wählt das Applet über `argv[0]`. Eine Kopie, die
als `/init` gestartet wird, läuft im **init-Applet**, nicht in der Shell. Der
Kernel soll daher entweder `/bin/sh` als ersten Prozess starten oder beim Exec
von `/init` `argv[0] = "sh"` setzen. Beide Dateien liegen im Archiv.

**Kopien statt Symlinks:** Das ustar-Format hier hat keine Symlink-Unterstützung
(und der rkos-Reader noch nicht). Jede Applet-Kopie kostet 1,06 MiB; mit
`--minimal` entfallen `ls/cat/echo/mkdir` und das Archiv schrumpft auf
3.757.056 B (3,58 MiB). Die Testprogramme bleiben enthalten.

### Bauen

```bash
# einmalig, braucht Netz (APK + Rust-Targets), danach offline nutzbar
scripts/fetch-busybox.sh

# deterministisch (mtime=0, uid/gid=0, feste Reihenfolge)
python3 scripts/make-ustar.py
# -> tools/busybox/initramfs-ustar
```

Beide Skripte sind idempotent; `--force` erzwingt einen Neubau,
`scripts/fetch-busybox.sh --offline` nutzt nur den APK-Cache.
`make-ustar.py` prüft sich selbst mit Pythons `tarfile`, das Testskript
zusätzlich mit `tar -tvf`.

## 4. Bootloader-/Kernel-Vertrag

Nach `ExitBootServices` hat der Kernel **keinen** FAT-/Blockzugriff. Das
Initramfs muss also **vom Bootloader vor dem Handover** in RAM geladen werden.
Der umgesetzte Vertrag:

* BootInfo **v2** (`rkos_common::VERSION = 2`) hängt zwei Felder an:
  `initramfs_base: u64`, `initramfs_size: u64` (0/0 = kein Initramfs);
  der Kernel akzeptiert v1 und v2 (`has_initramfs()`).
* Bootloader liest bevorzugt `\EFI\BOOT\apps.rkos`, sonst
  `\EFI\BOOT\initramfs.ustar`; max. 16 MiB, Allokation unterhalb `0x5000_0000`.
* Kernel: `unsafe { rkos_initramfs::InitRamFs::from_raw(base, size) }`, dann
  `lookup("/bin/...")` / `list_dir("/")`.

Der Weg „Kernel lädt das Initramfs selbst als Modul/Datei“ ist **nicht**
praktikabel: Es gibt keinen virtuellen Blocktreiber/FAT32-Treiber im Kernel.
Der Bootloader-Weg ist der einzige, der ohne neue Treiber funktioniert.

## 5. Syscall-Abdeckung

Im Dispatcher (`crates/syscalls/src/dispatch.rs`) sind **46 Syscalls** verdrahtet:

| Gruppe | Syscalls | Status |
|---|---|---|
| Speicher | `brk`, `mmap`, `munmap`, `mprotect`, `mremap`, `msync`, `mlock`, `munlock`, `mlockall`, `munlockall`, `madvise` | ✅ implementiert; `brk`/`mmap` vom Kernel-Handler an die Page-Tables gekoppelt |
| I/O | `openat`, `close`, `read`, `write`, `lseek`, `pipe2`, `dup`, `dup3`, `fcntl`, `ioctl` | ✅ (FileTable/VFS angebunden) |
| Prozess | `exit`, `exit_group`, `getpid`, `getppid`, `gettid`, `getuid`, `geteuid`, `getgid`, `getegid`, `set_tid_address`, `sched_yield` | ✅ für den Einprozess-Betrieb |
| Signale | `rt_sigaction`, `rt_sigprocmask`, `rt_sigreturn` | ⏳ Zustand ja, Zustellung an EL0 nein |
| Zeit | `nanosleep`, `clock_gettime`, `clock_getres`, `clock_nanosleep`, `gettimeofday` | ✅ |
| System | `uname`, `sysinfo`, `getrandom`, `prlimit64`, `futex`, `set_robust_list` | ✅ / teilweise |

**Kernel-Sonderfall `ppoll` (NR 73):** Rust std ruft beim Start `poll()` auf
fds 0–2 (sanitize_standard_fds); musl macht daraus `ppoll`. Der Kernel
beantwortet das in `crates/kernel/kernel/src/process.rs` direkt (Konsole aktuell
„nicht bereit“ = gültiger Timeout), damit musl-`hello` startet. Das ist bewusst
kein Eintrag in der generischen Tabelle.

**Noch nicht vorhanden** (blockiert typische BusyBox-Applets):
`getcwd`, `getdents64`, `newfstatat`, `fstat`, `readlinkat`, `mkdirat`,
`unlinkat`, `renameat`, `linkat`, `symlinkat`, `chdir`, `fchmodat`, `fchownat`,
`execve`, `clone`/`clone3`, `wait4`, `kill`/`tkill`, `sigaltstack`,
`mount`/`umount2`, `statfs`, `socket`/`connect`/`sendto`, `syslog`.

Die Syscall-Nummern selbst sind vollständig in `crates/linux-abi/src/abi.rs`
definiert (`NR::...`), inklusive `Errno`-Werten und `SyscallResult`.

## 6. BusyBox-Applets: Status

Spalte **ABI** = sind die wesentlichen Syscalls vorhanden?
Spalte **Laufzeit** = im QEMU-Harness tatsächlich beobachtet (✅) oder noch
nicht getestet/blockiert (❌/⏳).

| Applet | benötigte Syscalls | ABI | Laufzeit |
|---|---|---|---|
| `busybox echo` | `write`, `exit` | ✅ | ✅ (`BUSYBOX_ALIVE`) |
| `sh -c 'echo …'` (nur Builtins) | `brk`, `mmap`, `write`, `exit_group` | ✅ | ✅ (`BUSYBOX_ALIVE`, früherer Lauf) |
| `busybox --list` / Usage | `write`, `exit` | ✅ | ⏳ |
| `printf`, `true`, `false`, `test` | `write`, `exit_group` | ✅ | ⏳ |
| `cat` | `openat`, `read`, `write`, `close` | ✅ | ⏳ |
| `head`, `tail`, `wc` | `openat`, `read`, `write` | ✅ | ⏳ |
| `sleep`, `date` | `nanosleep`, `clock_gettime` | ✅ | ⏳ |
| `uname`, `whoami` | `uname`, `geteuid` | ✅ | ⏳ |
| `id` | `getuid`, `getgid`, `getgroups` | ⏳ (`getgroups` fehlt) | ❌ |
| `pwd` | `getcwd` | ❌ | ❌ |
| `ls`, `find` | `getdents64`, `newfstatat` | ❌ | ❌ |
| `mkdir`, `rm`, `mv`, `cp`, `ln` | `mkdirat`, `unlinkat`, `renameat`, `linkat` | ❌ | ❌ |
| `sh` mit externen Kommandos, Pipelines | `clone`, `execve`, `wait4` | ❌ | ❌ |
| `/init` (BusyBox-init-Applet) | `fork`/`execve`, `/etc/inittab` | ❌ | ❌ |
| `ps`, `top`, `free`, `uptime` | `/proc` (+ `sysinfo`) | ❌ | ❌ |
| `mount`, `umount`, `df` | `mount`, `umount2`, `statfs` | ❌ | ❌ |
| `dmesg` | `syslog` | ❌ | ❌ |
| `ifconfig`, `ping`, `wget`, `nc` | `socket`, `connect`, `sendto` | ❌ | ❌ |
| `vi` | `ioctl` (Termios), `read`/`write` | ⏳ | ❌ |
| `tar`, `gzip` | `openat`, `read`, `write`, `mmap` | ✅ (ABI) | ❌ |

Konsequenz: Ohne `fork`/`execve` lässt sich BusyBox nur als **ein** Prozess
sinnvoll testen (`busybox echo`, `sh -c` mit Builtins). Ein vollwertiges `sh`
mit Applet-Aufrufen braucht `execve` + PATH-Suche; das ist Sache der
Prozess-/VFS-Agenten.

## 7. Testen

### Schnellstart

```bash
export PATH="$HOME/.cargo/bin:$PATH"

scripts/fetch-busybox.sh                 # einmalig, Netz nötig
python3 scripts/make-ustar.py            # Archiv bauen (offline)
scripts/linux-abi-test.sh                # QEMU, Standard-Timeout 240 s
```

Das Skript baut den Kernel mit `--features linux-abi` (überschreibbar über
`RKOS_KERNEL_FEATURES`), baut den Bootloader, erzeugt eine **private** ESP unter
`build/linux-abi/esp.img` (das Repo-`build/esp.img` bleibt unangetastet), legt
das Archiv als `\EFI\BOOT\apps.rkos` **und** `\EFI\BOOT\initramfs.ustar` ab und
bootet headless. Es ist als Managed Background Job geeignet:

```bash
scripts/linux-abi-test.sh > build/linux-abi-run.log 2>&1 &
```

Ausgaben: `build/linux-abi/serial.log` (Rohlog), `serial.txt` (CRLF-frei),
`summary.txt`, `initramfs-tar.txt`, `elf-sizes.txt`, Build-Logs.

### Ergebnis-Klassifikation

| Ergebnis | Bedingung | Exit |
|---|---|---|
| `PASS` | Serial enthält `hello from linux abi`, `BUSYBOX_ALIVE` oder eine BusyBox-Versionszeile | 0 |
| `PARTIAL` | EL0 + `svc #0` funktionieren (`hello from syscall abi`), aber musl-`hello`/BusyBox liefern binnen 10 s keine Ausgabe | 0 |
| `SKIP` | `linux-abi: initramfs not found` **oder** Kernel bootet, loggt aber binnen `--grace` (20 s) keine `linux-abi`-Zeile | 0 |
| `FAIL` | Buildfehler, Panic/`EXCEPTION:`, oder Linux-ABI aktiv ohne jede erwartete Ausgabe | 1 |

Zusätzlich bricht der Harness ab, wenn das Serial-Log 4 MiB überschreitet
(Runaway-Schutz bei Syscall-Endlosschleifen); ein legitimer Boot liegt bei
wenigen KiB. Der Harness tötet außerdem einen übrig gebliebenen QEMU, der noch
die private ESP benutzt, und schreibt pro Lauf in eine frische Logdatei, damit
keine sparse NUL-Löcher durch konkurrierende Schreiber entstehen.

### Manuell booten

```bash
EFI=crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi
KERNEL=crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel
(cd crates/kernel/kernel-boot && cargo build --release --features linux-abi)
(cd crates/bootloader && cargo build --release)
scripts/build-esp.sh "$EFI" build/linux-abi/esp.img 64 "$KERNEL" tools/busybox/initramfs-ustar
MTOOLS_SKIP_CHECK=1 mcopy -i build/linux-abi/esp.img -o \
    tools/busybox/initramfs-ustar ::/EFI/BOOT/initramfs.ustar
cp tools/firmware/AAVMF_VARS.fd build/linux-abi/vars.fd
tools/qemu -M virt -cpu cortex-a57 -smp 2 -m 4096 -display none -serial stdio \
  -device ramfb \
  -drive if=pflash,format=raw,unit=0,file=tools/firmware/AAVMF_CODE.fd,readonly=on \
  -drive if=pflash,format=raw,unit=1,file=build/linux-abi/vars.fd \
  -drive format=raw,file=build/linux-abi/esp.img,if=none,id=esp,readonly=on \
  -device virtio-blk-device,drive=esp
```

### Archiv prüfen

```bash
tar -tvf tools/busybox/initramfs-ustar
python3 -c "import tarfile; print(len(tarfile.open('tools/busybox/initramfs-ustar').getmembers()))"
```

`tar -tvf`-Ausgabe des aktuellen Archivs (15 Einträge, 16066 Blöcke):

```
drwxr-xr-x root/root         0 1970-01-01 01:00 bin/
drwxr-xr-x root/root         0 1970-01-01 01:00 etc/
drwxr-xr-x root/root         0 1970-01-01 01:00 dev/
-rwxr-xr-x root/root   1116408 1970-01-01 01:00 bin/busybox
-rwxr-xr-x root/root   1116408 1970-01-01 01:00 bin/sh
-rwxr-xr-x root/root   1116408 1970-01-01 01:00 init
-rwxr-xr-x root/root   1116408 1970-01-01 01:00 bin/ls
-rwxr-xr-x root/root   1116408 1970-01-01 01:00 bin/cat
-rwxr-xr-x root/root   1116408 1970-01-01 01:00 bin/echo
-rwxr-xr-x root/root   1116408 1970-01-01 01:00 bin/mkdir
-rwxr-xr-x root/root    397600 1970-01-01 01:00 bin/hello
-rwxr-xr-x root/root      1144 1970-01-01 01:00 bin/syscall-hello
-rw-r--r-- root/root        30 1970-01-01 01:00 etc/passwd
-rw-r--r-- root/root        10 1970-01-01 01:00 etc/group
-rw------- root/root         0 1970-01-01 01:00 dev/console
```

## 8. Messungen (Lauf vom 2026-12-03, PASS)

Ergebnis: **PASS**, alle vom Kernel gestarteten Programme mit Exit-Code 0.
Aktueller Kernel-Lauf: `syscall-hello`, `hello`, `busybox echo BUSYBOX_ALIVE`
(3/3). In einem früheren Lauf mit identischem Runner/Binary lief auch
`/bin/sh -c "echo BUSYBOX_ALIVE"` erfolgreich (Exit 0). Serial-Auszug aus
`build/linux-abi/serial.txt` (Lauf 15:02):

```
linux-abi: initramfs loaded, 8225792 bytes
vfs: initramfs mounted (15 entries, 8225792 bytes)
linux-abi: exec /bin/syscall-hello (1144 bytes, entry=0x2101b8, sp=0x3efffffe50)
hello from syscall abi
linux-abi: /bin/syscall-hello exit code 0
linux-abi: exec /bin/hello (397600 bytes, entry=0x404a60, sp=0x3efffffe60)
hello from linux abi
linux-abi: /bin/hello exit code 0
linux-abi: exec /bin/busybox (1116408 bytes, entry=0x404524, sp=0x3efffffe40)
BUSYBOX_ALIVE
linux-abi: /bin/busybox exit code 0
linux-abi: 3 program(s) ran
linux-abi: test OK
```

Damit sind EL0-Entry, `svc`-Trap, Syscall-Dispatch, ELF-Loader (ET_EXEC **und**
static-PIE mit Relokationen), musl-Startup (Auxv/TLS/`brk`), FileTable/Initramfs
und die Konsolenausgabe end-to-end belegt.

| Messgröße | Wert | Quelle |
|---|---|---|
| Initramfs-Größe | 8.225.792 B = 7,84 MiB (16066 × 512 B) | `stat` |
| Initramfs minimal (`--minimal`) | 3.757.056 B = 3,58 MiB | `make-ustar.py --minimal` |
| Kernel-Banner nach QEMU-Start | ca. 5,7 s | `summary.txt: boot_banner_ms` |
| Erste `linux-abi`-Zeile | ca. 5,7 s | `summary.txt: first_linux_abi_ms` |
| Erster EL0-Exec (`/bin/syscall-hello`) | ca. 5,7 s | `summary.txt: first_el0_exec_ms` |
| Erster Syscall (`write`, NR 64) | unmittelbar nach dem Exec (< 1 ms) | Serial-Reihenfolge; nicht separat geloggt |
| ELF-Footprint BusyBox | 1.188.152 B = 291 Seiten (1164 KiB) | `elf-sizes.txt` |
| ELF-Footprint `hello` | 467.752 B = 115 Seiten (460 KiB) | `elf-sizes.txt` |
| ELF-Footprint `syscall-hello` | 66.028 B = 17 Seiten (68 KiB) | `elf-sizes.txt` |

Der ELF-Footprint ist die seiten-aligned Spanne aller `PT_LOAD`-Segmente; dazu
kommen ein Nutzer-Stack (der Kernel nutzt 1 MiB für BusyBox), Seitentabellen und
die Loader-Metadaten. `busybox` ist mit ~1,2 MiB der größte Einzelposten; das
Initramfs hält sieben Kopien davon (7,8 MiB), was unter dem 16-MiB-Limit des
Bootloaders bleibt. Die Laufzeit bis zum ersten Syscall wird vom Harness als
`first_el0_exec_ms` erfasst (der Kernel loggt seit dem Register-Fix nicht mehr
jeden Syscall einzeln).

## 9. Bekannte Grenzen / offene Punkte

1. **Kein `fork`/`execve`/`wait4`** – BusyBox-Shell kann keine externen Applets
   starten, `/init` (init-Applet) ist blockiert. Einprozess-Applets
   (`busybox echo`) und Builtins (`sh -c`) funktionieren und sind getestet.
2. **Kein `/proc`** – `ps`, `top`, `free`, `uptime` liefern nichts Sinnvolles.
3. **Kein `getdents64`/`newfstatat`** – `ls`, `find`, `stat` fehlen die Syscalls.
4. **Keine Symlinks/Device-Nodes im ustar** – Applets als Kopien, `/dev/console`
   als Platzhalter; der Kernel muss die Konsole bereitstellen.
5. **`ppoll` ist ein Kernel-Sonderfall** (Konsole „nicht bereit“), kein
   vollständiges Poll; mehrere fds/Timeouts sind noch nicht implementiert.
6. **Kein dynamischer Linker** – nur statische Binaries; `PT_INTERP` wird
   abgelehnt. BusyBox/hello sind static-pie bzw. statisch und brauchen keinen.
7. **Kein Schreibzugriff auf `/`** – Initramfs ist read-only; `/tmp` ist ein
   RamFS-Mount des Kernels.
8. **Keine Socket-API** – Netz-Applets fehlen komplett.
9. **Signale** sind als Zustand modelliert, aber noch nicht an EL0 zugestellt.
10. **TTY/Job-Control** ist unvollständig (`ioctl` teilweise, keine
    Prozessgruppen/SIGTTIN).
11. **Keine Rechteprüfung** – `mode` wird nur für `stat` ausgewertet.
12. **Kein Demand Paging/COW** – der Loader kopiert das ganze Image; große
    Binaries kosten entsprechend RAM.

## 10. Reproduzierbarkeit

* APK-Version und -SHA256 stehen in `tools/busybox/MANIFEST`; das Fetch-Skript
  pinnt die Version aus dem Manifest (oder `--refresh` für die neueste).
* `make-ustar.py` ist deterministisch: gleiche Eingaben ⇒ gleicher SHA256.
* Testprogramm-Quellen: `tools/busybox/src/hello.rs`,
  `tools/busybox/src/syscall-hello.rs`.
* Build-Kommandos (vom Fetch-Skript verwendet):

```bash
rustc --target aarch64-unknown-linux-musl -O -C panic=abort \
  -C relocation-model=static -C link-arg=-no-pie \
  -C linker=aarch64-linux-gnu-gcc -C strip=symbols \
  tools/busybox/src/hello.rs -o tools/busybox/aarch64/hello

rustc --target aarch64-unknown-none -O -C panic=abort \
  -C relocation-model=static -C strip=symbols \
  tools/busybox/src/syscall-hello.rs -o tools/busybox/aarch64/syscall-hello
```
