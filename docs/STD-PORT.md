# Rust-`std`-Port für rkos

> **Stand 2026-12-03, Portierung vorerst eingestellt (Nutzerentscheid).**
> Fertig und grün: libstd baut vollständig für `aarch64-rkos` inklusive
> `pal/rkos/net/` und `termios/` (`scripts/build-std.sh`, Exit 0, 15 s);
> 35/35 Host-Tests grün (`cd std-port/host-tests && cargo +nightly test`, davon
> 23 für Netz/Termios). Vorhanden: `std::net`-PAL (Socket, `sockaddr_in`,
> `/etc/hosts`, DNS-Stub, Timeouts, `SO_REUSEADDR`/`TCP_NODELAY`/`SO_RCVTIMEO`),
> Termios-ABI + `IsTerminal`, Dispatch-Patches für `sys/net/*` und
> `sys/io/is_terminal`, QEMU-Testskript `scripts/std-net-test.sh` (SKIP-fähig).
> **Offen (Kernel):** AF_INET/AF_INET6-Sockets sowie `setsockopt`,
> `getsockopt`, `sendto`, `recvfrom`, `shutdown`; `fcntl(F_SETFL/O_NONBLOCK)`
> wirksam; `getcwd`, `fsync`, `umask` im Dispatch. Bis dahin liefert
> `std::net` sauber `EAFNOSUPPORT`/`ENOSYS` → `Unsupported`. Der QEMU-TCP-Echo
> ist damit noch nicht belegbar (Skript endet mit `result=SKIP`).

Stand: 2026-12-03 · Status: **M1 grün** (std baut, `std-hello` läuft in QEMU)

> **Pausiert per Nutzerentscheid (2026-12-03, 18:45).** Der Stand ist
> gesichert: `scripts/build-std.sh` und `scripts/build-std.sh --core` sind grün,
> `std-hello` läuft in QEMU. Offene Punkte (v. a. die Syscall-Lücken in §5 und
> der externe `build-apps.sh`-Fehler in `crates/apps/terminal-shell`) bleiben
> dokumentiert; es werden keine weiteren Änderungen vorgenommen.

> **Phase C (Threads/Sync/TLS) bei Pause:** PAL + Dispatch-Patches fertig
> (`pal/rkos/{thread.rs,sync/*,thread_local/*}`), 22 Host-Tests grün
> (`scripts/std-thread-test.sh`), `rkos-sys`-Thread/TLS-Wrapper 21 Tests grün,
> `std-thread-demo` baut und linkt (171 KiB). QEMU-Lauf wurde nicht mehr
> gestartet (`scripts/std-thread-demo-test.sh` liegt bereit). Kernel hat
> `mmap_hint` inzwischen pro TGID gefixt — der letzte Blocker für Threads, die
> nach dem Clone allozieren.

rkos bekommt ein eigenes `std`-Target `aarch64-rkos`. Der Port ist ein
**Overlay über `rust-src`** (kein libc, keine Kernel-Änderung):

- neues PAL `library/std/src/sys/pal/rkos/`, modelliert nach `sys/pal/unix`,
- Syscalls direkt über `crates/rkos-sys` (`svc #0`, Linux-Nummern),
- `std` wird per `-Z build-std` aus dem gepatchten `rust-src` gebaut,
- Apps sind normale `fn main()`-Programme mit
  `#![feature(restricted_std, rt)]` (siehe Abschnitt *App-Start*).

## 1. Architektur

```
crates/rkos-sys                 Raw-Syscalls + Errno + ABI-Konstanten + Host-Mock
std-port/targets/aarch64-rkos   Target-Spec
std-port/patches/std/...        Overlay über library/std/src/...
std-port/patches-core/...       nur std-core (--core)
std-port/probe                  Build-Gate (minimale std-Binary)
scripts/build-std.sh            staging + build-std
scripts/build-std-app.sh        App gegen den Port bauen
scripts/std-hello-test.sh       QEMU-End-to-End
crates/apps/std-hello           Hello-std-App (Prozess-ELF)
```

### Target-Spec

`std-port/targets/aarch64-rkos.json`:

| Feld | Wert | Grund |
|---|---|---|
| `arch` / `llvm-target` | `aarch64` / `aarch64-unknown-none` | EL0-AArch64, Bare-Metal-Codegen |
| `os` | `rkos` | `cfg(target_os = "rkos")` in std/PAL |
| `relocation-model` | `static` | `ET_EXEC` wie die anderen rkos-Apps |
| `panic-strategy` | `abort` | kein Unwinder, `panic_abort` |
| `singlethread` | `true` | M1: ein EL0-Thread, `no_threads`-Sync/TLS |
| `crt-objects-fallback` | `false` | kein crt1.o; `_start` kommt aus der App |
| `disable-redzone` | `true` | konsistent mit dem Kernel-Target |
| `target-pointer-width` | `64` | AArch64 |

`target_family` bleibt leer: rkos ist **kein** Unix, `libc` wird nicht
eingebunden (wird aber für den std-Build mitkompiliert und nicht benutzt).

### Syscall-ABI

Linux-AArch64-Nummern in `x8`, Argumente in `x0..x5`, `svc #0`, Ergebnis in
`x0` (`>= 0` Erfolg, `< 0` = `-errno`). `rkos_sys::syscall::{raw,
syscall0..syscall6}` kapselt das; `rkos_sys::fs/mm/process/time/thread/net`
sind typisierte Wrapper. Auf x86_64 läuft jeder Call durch einen
Mock-Dispatcher (`rkos_sys::syscall::mock::set(fn(usize,[usize;6])->i64)`),
damit PAL-Logik ohne Kernel host-testbar ist.

### Runtime-Start (`args`/`env`)

`_start` in der App liest den Linux-Initial-Stack (`SP → argc`, dann
`argv[]`, `envp[]`, Auxv) und ruft `std::rt::lang_start(main, argc, argv, 0)`.
Der PAL-`init`-Hook merkt sich `argc`/`argv`; `std::env::args` liest daraus,
`std::env::vars` folgt `argv + argc + 1`.

Damit `lang_start` von Apps aufrufbar ist, macht `patches/std/rt.rs` es
`pub` (nightly 1.102 hat es privat gemacht; der Rest der Datei ist identisch).

Der Kernel übergibt beim Start von `/system/start` bereits `/system/start`
als `argv[0]` — der QEMU-Test zeigt `args = 1 ["/system/start"]`.
App-spezifische Argumente kann der Launcher später ergänzen.

## 2. PAL-Matrix

| Modul | Pfad | Inhalt | Owner | Status | Tests |
|---|---|---|---|---|---|
| `pal` | `sys/pal/rkos/mod.rs` | `cvt`/`cvt_r`/`cvt_nz` (−errno), Moduldeklarationen | std-core | ✅ | Build |
| `common` | `pal/rkos/common.rs` | `init`, `cleanup`, `abort_internal`, `unsupported()` | std-core | ✅ | Build |
| `alloc` | `pal/rkos/alloc.rs` | `System` = ein `mmap` pro Allokation, Header mit Base/Länge | std-core | ✅ | QEMU |
| `args` | `pal/rkos/args.rs` | `argv` aus dem Initial-Stack, `Vec<OsString>` | std-core | ✅ | QEMU |
| `env` | `pal/rkos/env.rs` | `envp` lesen; `setenv`/`unsetenv` = `Unsupported` | std-core | ✅ | Build |
| `stdio` | `pal/rkos/stdio.rs` | Stdin/Stdout/Stderr über `read`/`write` fd 0/1/2 | std-core | ✅ | QEMU |
| `os`/`exit` | `pal/rkos/os.rs`, `sys/exit.rs` | `exit`/`exit_group`, `getpid`, `abort` | std-core | ✅ | QEMU |
| `io_error` | `pal/rkos/io_error.rs` | errno → `io::ErrorKind`, `format_error` | std-core | ✅ | Build |
| `fs` | `pal/rkos/fs/` | File/OpenOptions/Dir/ReadDir/stat | std-fs | ✅ | 14 Host |
| `time` | `pal/rkos/time.rs` | `SystemTime`/`Instant` über `clock_gettime` | std-time | ✅ | Host |
| `process` | `pal/rkos/process.rs` | `Command`/`Child`/`ExitStatus`, `fork+execve`, Pipes | std-time | ⚠️ baut, `spawn` braucht Kernel-Support | 35 Host |
| `random` | `pal/rkos/random.rs` | `getrandom(2)` + Fallback | std-time | ✅ | Host |
| `net` | `pal/rkos/net.rs`, `termios` | AF_UNIX-Sockets, `sockaddr`, `isatty`/`TIOCGWINSZ` | std-net | ⚠️ baut, AF_INET = `ENOSYS` | Host |
| `thread` | `pal/rkos/thread.rs` | `Thread::new` über `clone`, `sleep`, `yield` | std-thread | ⚠️ M1 singlethread | 22 Host |
| `sync` | `pal/rkos/sync/` | Futex-Mutex/Condvar/RwLock/Once/Parker | std-thread | ⚠️ M1 no_threads | 16 Host |
| `thread_local` | `pal/rkos/thread_local/` | Key-basierte TLS | std-thread | ⚠️ M1 no_threads | Host |

⚠️ = Code ist vorhanden und kompiliert; die Laufzeitfunktion hängt an
Kernel-Syscalls bzw. ist im M1-Target absichtlich singlethreaded.

## 3. Build

```bash
scripts/build-std.sh            # std + Probe (Build-Gate)
scripts/build-std.sh --core     # nur std-core-Overlay
scripts/build-std.sh --clean    # generierte Bäume löschen
scripts/build-std-app.sh crates/apps/std-hello/Cargo.toml --features std
scripts/build-apps.sh           # System-Paket inkl. std-hello.elf
scripts/std-hello-test.sh       # QEMU: baut, bootet, prüft Serial + Screenshot
```

Ablauf von `build-std.sh`:

1. nightly + `rust-src` sicherstellen (einmalig).
2. `std-port/toolchain/` per `cp -al` (Hardlinks) aus dem echten Sysroot —
   die rustup-Installation bleibt unangetastet.
3. `std-port/rust/library/` = frisches `library/` + Overlay aus
   `std-port/patches/std/` (Pfade spiegeln `library/std/src/`).
4. `crates/rkos-sys` → `library/rkos-sys` vendoren, als Workspace-Member und
   `std`-Dependency eintragen (`rustc-dep-of-std`-Shim für `core`).
5. Sysroot-Symlink der privaten Toolchain auf den gepatchten Baum.
6. `cargo rustc -Z build-std=std,panic_abort
   -Z build-std-features=compiler-builtins-mem --target aarch64-rkos.json`.

Details zu den Fallstricken:

- **`cargo -Z build-std` liest immer `<sysroot>/lib/rustlib/src/rust/library`.**
  Deshalb die private Toolchain-Kopie + Symlink; ein bloßes Kopieren nach
  `std-port/rust/` würde von Cargo ignoriert.
- **`core` für `rkos-sys`:** Dependencies der std-Graph-Crates finden `core`
  nur über den `rustc-std-workspace-core`-Shim (Feature `rustc-dep-of-std`),
  denselben Weg gehen `hashbrown` und `libc`.
- **`memcpy`/`strlen`:** `compiler-builtins-mem` liefert die Mem-Intrinsics;
  `strlen` fehlt dort und kommt aus `crates/rkos-sys/src/mem.rs`.
- **Linker-Script:** `cargo rustc -- -C link-arg=-Tapp.ld …` statt
  `[target.aarch64-rkos]`-Rustflags — bei JSON-Targets greift die
  Cargo-Config-Sektion nicht zuverlässig.
- **`restricted_std`:** jedes App-Crate braucht
  `#![feature(restricted_std)]` (unbekanntes Target).
- **`lang_start`:** nightly 1.102 hat es privat gemacht → `patches/std/rt.rs`.

## 4. Etappen

| Etappe | Inhalt | Status |
|---|---|---|
| **M1** | Target, Build-Pipeline, `rkos-sys`, PAL-Skelett, `alloc`/`args`/`env`/`stdio`/`os`/`exit`, `std-hello` in QEMU, Doc | ✅ |
| **M2** | FS/Time/Process/Random/Net/Threads/Sync/TLS vollständig grün; echte `System`-Heap-Allokation (Size-Classes statt 1 mmap/Alloc); `setenv`/`unsetenv`; Args vom Launcher; Kernel-Syscall-Lücken schließen | offen |
| **M3** | Threads produktiv (`clone(CLONE_VM)` + TLS + echte Futex-Queue), `singlethread` aus, `cargo test`-Support für rkos, std-Testsuite-Teilmenge in QEMU | offen |

## 5. Offene Syscall-Anforderungen an den Kernel

Der rkos-Dispatch kennt 63 Syscalls (Stand heute). Für `std` fehlen:

| Syscall | Betroffen | Auswirkung / Workaround |
|---|---|---|
| `newfstatat`, `fstat`, `statx` | `std::fs::metadata`, `File::metadata`, `read_dir`-Attribute | **fehlt**; `fs` liefert `ENOSYS` |
| `mkdirat`, `unlinkat`, `renameat` | `create_dir`, `remove_file/dir`, `rename` | **fehlt** (`ENOSYS`) |
| `readlinkat` | `fs::read_link`, `canonicalize` | **fehlt** |
| `fchmodat`, `utimensat`, `faccessat` | `set_permissions`, `set_times`, `exists` | **fehlt** |
| `chdir`, `getcwd` | `env::set_current_dir`, `env::current_dir` | **fehlt**; relative Pfade via `AT_FDCWD` funktionieren |
| `setsockopt`, `getsockopt`, `sendto`, `recvfrom`, `shutdown` | `TcpStream`/`UdpSocket`-Optionen | **fehlt** |
| `AF_INET`/`AF_INET6` | TCP/UDP | Kernel hat nur AF_UNIX (Mini-Surface) → `EAFNOSUPPORT` |
| `futex(FUTEX_WAIT_BITSET/WAKE_BITSET)` | `std::thread`-Parken mit Deadline | fehlt; PAL nutzt `FUTEX_WAIT` mit Neuberechnung |
| `clone(CLONE_VM\|CLONE_THREAD\|CLONE_SETTLS\|CLONE_CHILD_CLEARTID)` | `thread::spawn` | Dispatch vorhanden, Thread-Semantik (gemeinsamer Adressraum/TLS) muss verifiziert werden |
| `mprotect` | JIT/`mmap`-Rechte | vorhanden, aber rkos akzeptiert `prot` ohne Enforcement (ok für M1) |

Vorhanden und vom Port genutzt: `read`, `write`, `openat`, `close`, `lseek`,
`getdents64`, `pipe2`, `dup`/`dup3`, `fcntl`, `ioctl`, `mmap`, `munmap`,
`mremap`, `mprotect`, `brk`, `exit`/`exit_group`, `wait4`, `clone`, `execve`,
`futex` (WAIT/WAKE), `nanosleep`, `clock_gettime`, `getrandom`,
`set_tid_address`, `rt_sigprocmask`, `sched_yield`, `getpid`/`gettid`,
`uname`, `socket`/`socketpair`/`bind`/`listen`/`accept`/`connect`/`sendmsg`/
`recvmsg`/`accept4` (AF_UNIX).

## 6. Tests und Belege

| Suite | Ort | Ergebnis |
|---|---|---|
| `rkos-sys` Wrapper (Mock) | `crates/rkos-sys/tests/host.rs` | **18** grün |
| std-fs (stat/dirent/ops) | `std-port/dev` | **14** grün |
| std-thread (Futex/TLS/Sync) | `std-port/dev-thread` | **22** grün |
| std-time (time/process/pipe/random) | `std-port/host-tests` | **35** grün |
| Kernel-Syscalls | `crates/syscalls` | bestehende Suite |

**QEMU-Beleg** (`scripts/std-hello-test.sh`, Kernel mit `--features linux-abi`,
`/system/start = std-hello.elf`):

```
std-hello: hello from std
std-hello: Vec len = 5
std-hello: String = rkos std port M1
std-hello: args = 1 ["/system/start"]
std-hello: allocator ok
```

Artefakte: `std-port/evidence/std-hello-serial.log` und
`std-port/evidence/std-hello-serial.png` (gerenderte Serial-Ausgabe).
Ein Framebuffer-Screenshot ist bei diesem Test schwarz, weil der
Prozess-Konsolen-Pfad in rkos UART-only ist (`KernelUartIo`); für einen
echten Bildschirm-Beleg müsste `std-hello` eine Surface-App werden oder der
Kernel fbcon für EL0-stdout nutzen.

### `std::fs`-QEMU-Demo (`scripts/std-fs-demo.sh`)

`std-port/demos/std-fs-demo` ist ein echtes std-Binary (`std::fs`, `println!`)
und läuft als `/system/start`:

```
STD-FS-DEMO start
motd: rkos 0.2.0 - std::fs Demo
tmp roundtrip: ok
apps: ["hello"]
metadata: Unsupported (known kernel gap)
mkdirat: Unsupported (known kernel gap)
STD-FS-DEMO OK
```

Damit sind `openat`/`read`/`write`/`lseek`/`getdents64`/`close` im
std-Pfad belegt. Artefakt: `build/std-fs-demo/serial.log`.

PAL (`std-port/patches/std/sys/pal/rkos/fs/`): `file.rs` (File, `Drop` → close),
`open_options.rs` (Unix-Flags inkl. `O_CLOEXEC`/`O_NOFOLLOW`/`O_NONBLOCK`),
`attr.rs` (`FileAttr`, `Permissions`-read-only-Bit), `dir.rs` (`Dir`,
`ReadDir`, `DirBuilder`), `ops.rs` (stat/unlink/rename/link/symlink/readlink,
manuelles `canonicalize` über `lstat`+`readlinkat`, `copy`, `remove_dir_all`),
`dirent.rs` (`linux_dirent64`-Parser) und `stat.rs` (128-Byte-AArch64-Layout
aus 256-Byte-Puffer). Da rkos nicht `target_family = "unix"` ist, gibt es
kein `std::os::fd`: `File`/`Dir` besitzen den fd als `i32` und schließen ihn
selbst; Pfade laufen über `run_path_with_cstr`/`as_encoded_bytes`, nicht über
`std::os::unix`.

Fehler bleiben sichtbar: `ENOSYS` der fehlenden `*at`-Syscalls kommt als
`io::ErrorKind::Unsupported` an, der Rohwert (`raw_os_error() == 38`) bleibt
erhalten. `errno::kind()` ist die Referenz für das Mapping
(`ENOENT→NotFound`, `EACCES→PermissionDenied`, `EEXIST→AlreadyExists`,
`ENOTDIR/EISDIR`, `ENOSPC→StorageFull`, `EINVAL`, `ENOSYS`, …).

## 7. Bekannte Grenzen (M1)

- **Allocator:** eine `mmap`-Region pro Allokation (16-Byte-Header, Align-
  Handling). Korrekt, aber langsam; M2 baut einen Size-Class-Heap auf
  `brk`/`mmap`.
- **`env`:** read-only; `std::env::set_var`/`remove_var` liefern
  `Unsupported` (und paniken dadurch in std, wie auf anderen Plattformen ohne
  Env-Block).
- **`net`:** nur AF_UNIX; TCP/UDP brauchen Kernel-Support.
- **Threads:** Target ist `singlethread`; `std::thread::spawn` liefert
  `Unsupported`, bis `clone`/TLS/Futex im Kernel verifiziert sind.
- **`fs`-Schreiboperationen:** hängen an den fehlenden `*at`-Syscalls.
- **panic:** `panic=abort`; Panic-Meldungen gehen über fd 2 (UART-Konsole),
  kein Backtrace.

## 8. Ownership

| Workstream | Module |
|---|---|
| std-core (Lead) | `rkos-sys`, Target, Build-Pipeline, `pal/rkos/{mod,common,alloc,args,env,stdio,os,io_error}`, `sys/{alloc,args,env,stdio,io/error,paths,exit,rt}`, `std-hello`, Docs |
| std-fs | `sys/pal/rkos/fs/`, `sys/fs/{mod,rkos}.rs` |
| std-time | `pal/rkos/{time,process,random}`, `sys/{time,process,random,pipe}`, `std-port/host-tests` |
| std-thread | `pal/rkos/{thread,sync,thread_local}`, `sys/{thread,sync,thread_local}` |
| std-net | `pal/rkos/{net,termios}`, `sys/net/…`, `sys/io/is_terminal` |

Regeln: Patch-Dateien sind **volle Ersatzdateien** unter
`std-port/patches/std/…` (Pfad = `library/std/src/…`), keine Diffs. Jede
Etappe endet mit grünem `scripts/build-std.sh` und `scripts/build-apps.sh`.

> **Status: PAUSIERT (Nutzerentscheid).** Die Arbeiten an `std` wurden
> eingestellt; die PAL-Bausteine (Target/Pipeline, fs/stdio, threads/futex,
> time/process, net) bleiben als Vorarbeit im Baum (`std-port/`), werden aber
> nicht weiterverfolgt. Fokus liegt wieder auf Terminal/Apps/DE.

> **Phase D (std-time) bei Pause:** `pal/rkos/{time,process,random}`,
> `sys/pipe` und die Dispatch-Patches (`sys/{time,process,random,pipe}/mod.rs`)
> kompilieren im Vollbuild; 12 Phase-D-Host-Tests (Zeitumrechnung, argv/envp,
> Mock-Pipe, getrandom-Fallback) sind grün, insgesamt 35/35. `std-time-demo`
> (Instant/SystemTime, `Command::output()`/`spawn()`+Pipe) und
> `scripts/std-demo-test.sh` liegen bereit, der QEMU-Lauf wurde aber **nicht
> erfolgreich abgeschlossen**: `/system/start` startet als std-Prozess, bricht
> jedoch in `sys/time/unsupported.rs` ab, weil das im gemeinsamen
> `std-port/target` wiederverwendete `std`-Artefakt aus einem älteren
> Patch-Stand stammt (stale build cache). Ein sauberer Rebuild
> (`rm -rf std-port/target/aarch64-rkos && scripts/build-std-demos.sh`) steht
> aus; der Zeit/Prozess-QEMU-Beleg ist damit **offen**, nicht erbracht.
> Kernel-Lücken für Phase D: FD-Tabelle pro Prozess (fork/`dup2`/CLOEXEC),
> `chdir`/`getcwd`, `kill`.
