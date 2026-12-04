# rkos Prozesse, Syscalls, Userland

Status: **verbindlich**.
Pflege: **Jede Änderung an Prozessmodell, Prozess-Syscalls, Kernel-Adapter
(`process_api.rs`/`process.rs`-Prozessarme), Runner-Hooks oder Prozess-Tests
aktualisiert dieses Dokument im selben Commit.**

## 1. Modell

Der EL0-Supervisor lebt in `process.rs` und ist **rkos-Prozessverwaltung**,
kein Linux-ABI. Die Linux-ABI-Crate liefert nur Syscall-Nummern/ELF-Frame-
Kompatibilität; sie bestimmt weder Modulname noch Log-Präfix.

- `/system/start` (`de.elf`) ist **PID 1** und läuft als EL0-Prozess. PID 0 ist
  der Idle-Task; endet PID 1, fällt der Kernel auf die UART-Notkonsole zurück.
- Jeder per `clone`/`fork` erzeugte Prozess hat einen **eigenen `UserSpace`**
  (eigene TTBR0-Page-Tables über `UserSpace::fork_from`, Eager-Copy ohne COW),
  eigenen Stack, brk- und mmap-Bereich. `execve` lädt in einen frischen
  `UserSpace` und behält die Prozess-Identität (PID, ppid, Exit-Signal).
- Apps werden per `clone` + `execve` gestartet, es gibt keinen In-Kernel-App-
  Loader (Kernel-Module über `crates/module-loader` sind davon getrennt).
  Der DE implementiert das in `crates/de-bin/src/sys.rs` (`spawn_app`,
  `reap_children`).
- **Kooperatives While-Blocking-Scheduling (Ist-Stand):** Der Runner hat keine
  Switch-/Resume-API, aber Blocking-Punkte. `run_until_exit` läuft bis `exit`,
  Fault oder **Yield** (`RunResult::is_blocked`, `SyscallHandler::take_block`).
  Geparkt wird in `ppoll` (Timeout > 0 oder NULL), `nanosleep`/
  `clock_nanosleep` (ms > 0) und `wait4` ohne `WNOHANG`; `sched_yield` gibt ab.
  `nanosleep` blockiert dabei **echt**: `ProcessService::block_sleep` speichert
  die absolute Deadline, `wake_expired` weckt den Prozess und
  `take_sleep_done` lässt den wiederholten Syscall sofort mit 0 zurückkehren.
  Während ein Prozess blockiert, laufen seine Kinder in Scheiben
  (`KernelHandler::run_child`/`run_runnable`): das Kind läuft bis zu seinem
  eigenen Blocking-Punkt, dann bekommt der Elternprozess die CPU zurück.
  Beim Resume gibt es zwei Fälle:
  - **Echter Blocking-Syscall** (`ppoll`/`nanosleep`/`futex`/`wait4`): die SVC
    wird um 4 Byte zurückgesetzt (`pc -= 4`), der Syscall läuft beim Resume
    erneut (idempotente Readiness-Probe).
  - **Quantum-Yield** nach 32 Syscalls: der Runner hat EL0 bereits verlassen
    und den Kontext vor dem Syscall gespeichert; der Handler schreibt das
    Ergebnis (`Ok(v)` → `x0 = v`, `Err(e)` → `x0 = -e`) in den Resume-Kontext,
    ohne `pc` zurückzusetzen. Fehlt dieser Write, liefert z. B. ein
    `read(fd, buf, n)` beim Resume die fd-Zahl als „gelesene Bytes" und der
    Rest der Datei geht verloren (große Datei-Reads).
  - **Timeout 0 blockiert nie** (Readiness-Probe, z. B. musl-FD-Sanitizing):
    sonst würde das Kind bei jedem Resume dieselbe `ppoll(0)` wiederholen und
    nie bis `execve`/`exit` kommen (das war der PROC-TEST-Regressionsfall).
  - Der DE pollt mit Timeout und ruft `clock_nanosleep` für die Frame-Pacing;
    dabei bekommen die per `clone` gestarteten Apps (Terminal) ihre Scheiben.
  - **Round-Robin:** pro Aufruf bis zu 4 Kinder (`SLICE_BUDGET`), beginnend nach
    dem zuletzt gelaufenen Kind; ein blockiertes Kind beendet die Runde nicht.
    Quantum: 32 Syscalls (`SYSCALL_QUANTUM`) ohne SVC-Wiederholung.
  - **Log-Drossel:** `proc: run pid N` und `proc: pid N blocked` max. 1×/s
    (`devices.last_block_log_ms`).
  - `/system/start` läuft **nicht neben** Rescue-Shell/Idle; die Shell startet
    erst nach dem Exit von PID 1.
- Echte Preemption (100-Hz-Timer, `System::schedule`, Idle neben dem DE) fehlt;
  sie braucht eine Save/Restore-/Switch-API im Runner. Die dafür nötigen Daten
  (Space + EL0-Kontext je PID) hält `ProcessService` vor.

## 2. Syscalls (`crates/syscalls`, `crates/linux-abi`)

Alle Nummern sind Linux-AArch64. Auf arm64 gibt es **kein** `poll(2)`; die
Event-Loop nutzt `ppoll`/`pselect6`. Der Dispatcher ist
`dispatch(&mut SyscallCtx, nr, &SyscallArgs) -> SyscallResult` und liefert
`Ok(u64)` oder `Err(Errno)`; unbekannte Nummern → `ENOSYS`, nie ein Panic.

| Gruppe | Nummern |
|---|---|
| Speicher | `brk` 214, `munmap` 215, `mremap` 216, `mmap` 222, `mprotect` 226; `madvise` 233, `msync` 227, `mlock` 228, `munlock` 229 als No-ops |
| FDs | `openat` 56, `close` 57, `pipe2` 59, `getdents64` 61, `lseek` 62, `read` 63, `write` 64, `ioctl` 29, `dup` 23, `dup3` 24, `fcntl` 25 |
| Dateien | `newfstatat` 79, `fstat` 80, `mkdirat` 34, `fsync` 82, `fdatasync` 83 |
| Shared Memory | `memfd_create` 279, `ftruncate` 46, `mmap` 222 (`MAP_SHARED` + `ftruncate`-Groesse) |
| IPC (AF_UNIX) | `socket` 198, `socketpair` 199, `bind` 200, `listen` 201, `accept` 202 / `accept4` 242, `connect` 203, `sendmsg` 211, `recvmsg` 212 |
| Events | `ppoll` 73, `pselect6` 72 |
| Prozesse | `clone` 220, `execve` 221, `wait4` 260, `exit` 93 / `exit_group` 94, `getpid` 172, `getppid` 173, `gettid` 178, `kill` 129 (nur `sig == 0`, Liveness) |
| Zeit | `clock_gettime` 113, `clock_getres` 114, `clock_nanosleep` 115, `nanosleep` 101, `gettimeofday` 169, `reboot` 142 |

`fsync`/`fdatasync` teilen sich einen Handler (rkos trennt Daten und Metadaten
nicht); `close` flusht die Datei ebenfalls. `newfstatat`/`mkdirat` lösen den
Pfad im Kernel gegen das Prozess-cwd auf (`AT_FDCWD`); andere `dirfd`s →
`ENOTSUP`. `kill(pid, 0)` ist die einzige unterstützte Form (Liveness-Probe,
z. B. DE-Geisterfenster); jede andere Signalnummer → `ENOSYS`. `reboot` mit
`RK_REBOOT_CMD_USERLAND_RESTART` (nur PID 1) startet das Userland neu, alles
andere ist ein harter PSCI-Reset.

**Structs (aarch64, Little Endian):**

| Typ | Größe | Layout |
|---|---:|---|
| `RkFbInfo` (`rkos-abi`) | 24 B | `width,height,stride_px,format: u32; addr: u64` |
| `RkFbMode` (`rkos-abi`) | 8 B | `width,height: u32` |
| `msghdr` | 56 B | name/namelen, iov/iovlen, control/controllen, flags |
| `iovec` | 16 B | `base: u64, len: u64` |
| `cmsghdr` | 16 B | `len: u64, level: i32, type: i32`, danach `i32[]` (`SCM_RIGHTS`) |
| `sockaddr_un` | 110 B | `family: u16, path[108]` |
| `struct pollfd` | 8 B | `fd: i32, events: i16, revents: i16` |
| `FbVarScreenInfo` / `FbFixScreenInfo` | 160/80 B | Linux-fbdev-Compat |

**Fehlercodes:** `EFAULT` ungültiger User-Pointer; `EINVAL` Alignment/Größe/
Flags (z. B. `mmap`-Länge 0, `count` 0, unaligned `offset`); `ENOMEM` kein Adressraum; `EBADF` fd; `ENOSYS` unbekannt/nicht unterstützt; `ENOTTY` bzw.
`ENOTSUP` für unbekannte ioctls bzw. nicht mappbare Geräte; `EAGAIN` leerer
Socket/Futex; `MSG_CTRUNC`-Flag bei zu kleinem `msg_control`. Vollständig:
`docs/INTERFACES.md`, Abschnitt „Syscall-/Ressourcen-ABI“.

**rkos-Geräte-ABI:** `RKIO_FB_INFO/MODE_GET/MODE_SET/FLUSH` (0x524b1001–04) in
`crates/abi` (`rkos-abi`). Linux-fbdev (`0x4600`/`0x4601`/`0x4602`) ist ein
eigener Kompatibilitätssatz mit `fb_var_screeninfo` (160 B) bzw.
`fb_fix_screeninfo` (80 B) — kein Alias derselben Nummern. `de-bin` spricht
ausschließlich `rkos-abi`.

## 3. Kernel-Seite

### 3.1 Adapter `process_api.rs` (Besitzer: Conductor)

- `ProcessService`: besitzt das eine `rkos_proc::System` (Prozesstabelle,
  Signale, Scheduler-Zustand) und je PID einen Slot aus `UserSpace`,
  gespeichertem EL0-`UserContext`, `brk`/`mmap_hint`. API: `spawn_program`,
  `take_space`/`put_space`, `context`/`set_context`, `brk`/`set_brk`,
  `mmap_hint`/`set_mmap_hint`, `fork_child`, `next_child`, `take_runtime`,
  `exit_child`, `kill_child`, `reap`, `forget`, `discard`, `process_api`.
- `fork_child` = `rkos_proc::fork_process` (Flag-Validierung, Exit-Signal im
  Low-Byte, PID-Vergabe) + Space-/Kontext-Slot.
- `KernelProcess` implementiert `rkos_linux_abi::ProcessApi` über `System`
  (`pid`, `ppid`, `exit`/`exit_group`, `yield_now`, `sleep_ms`, `wait4`).
  `ProcessApi::fork`/`execve` liefern `ENOSYS`; die Syscall-Arme im Handler
  bedienen sie, weil der Trait weder `UserSpace` noch EL0-Frame noch VFS kennt.

### 3.2 `process.rs`: Arme (Conductor), übrige Kernel-Anbindung (Vulcan)

- `clone` 220: `UserSpace::fork_from(space)` (Eager-Copy), Kind-Kontext =
  EL0-Frame des Elternprozesses aus `SyscallHandler::set_context` mit
  `regs[0] = 0` (Rückkehr aus demselben `svc`), `CLONE_SETTLS` setzt
  `tpidr_el0`, `CLONE_PARENT_SETTID` schreibt die PID in den User-Space.
  `CLONE_VM` und ein expliziter Child-Stack → `ENOSYS`;
  `CLONE_CHILD_SETTID`/`CLONE_CHILD_CLEARTID` werden ignoriert (kein
  Futex-Wake).
- `execve` 221: Pfad im RKPK-VFS (`/system/start`, `/apps/*.elf`),
  `elf::load` in einen frischen `UserSpace` (`ET_EXEC`/`ET_DYN`),
  `stack::setup` (argc/argv/envp/auxv auf den User-Stack), `install()`,
  `pending_exec` → Runner springt auf `entry`/`sp`. Jeder Fehler lässt das alte
  Image unverändert. `O_CLOEXEC` wird dabei **nicht** geschlossen (eine globale
  `FileTableState` für alle Prozesse).
- `wait4` 260: erst `rkos_proc::wait4` (Reaping, Statusencoding
  `WIFEXITED`/`WIFSIGNALED`); gibt es keinen Zombie und ist `WNOHANG` nicht
  gesetzt, wird das nächste Kind mit seinem gespeicherten Kontext über
  verschachteltes `run_until_exit` gestartet, Exit/Fault über `System`
  verbucht, danach gereapt und der Status in den User-Space geschrieben.
  `rusage` (arg 3) bleibt im Kernel-Arm ungeschrieben (der generische
  `dispatch`-Arm nullt die 144 Byte); `WUNTRACED`/`WCONTINUED` werden nicht
  ausgewertet; `pid < -1` (Prozessgruppe) → `ENOSYS`.
- **Kein präemptiver Scheduler im Kernel:** `watchdog::irq_dispatch` ruft nur
  `timer::timer_tick()`; `rkos_proc::Scheduler`/`System::schedule` werden
  nirgends aufgerufen. Der 100-Hz-Timer dient Heartbeat/Watchdog **und**
  Schlaf-Deadlines: blockierte Prozesse tragen `Block.deadline_ms`,
  `ProcessService::wake_expired` weckt sie, `earliest_deadline` programmiert
  den Timer one-shot auf `min(10 ms, Deadline)`, der Idle-Pfad nutzt `wfi`.
  Es gibt weiterhin **keine Preemption** und kein Timer-Quantum; das DE paced
  sich selbst per `clock_nanosleep(16 ms)`.
- `reboot` 142: mit dem privaten Kommando `RK_REBOOT_CMD_USERLAND_RESTART`
  und PID 1 setzt der Arm `request_userland_restart`; `process::run` baut
  danach Adressräume, Fds und SHM-Arena ab und startet `/system/start` neu.
- `kill` 129: nur `sig == 0`; `is_alive(pid)` → 0, sonst `-ESRCH`.

### 3.3 Runner `crates/usermode` (Besitzer: Frontier)

- `UserSpace`: `map`, `map_physical`, `unmap`, `fork_from`/`clone_for_child`,
  `install`; `UserMemory` zusätzlich `map_anon`, `map_phys`, `unmap`.
- `entry::run_until_exit(space, ctx, handler)` ist die einzige Ausführungs-API
  (blockierend bis `exit`/Fault).
- **TLB bei Adressraumwechsel:** `UserSpace` flusht die komplette TLB
  (`tlbi vmalle1is`, `flush_tlb_all`) statt `aside1is` für die ASID. Unter HVF
  (`-accel hvf -cpu host`) entfernte der ASID-Flush die alte Übersetzung einer
  User-VA nicht; da alle Apps bei `0x6000_0000` linken, holte der neue Prozess
  nach `de` → `terminal` die Instruktionen des alten Images (Speicher und
  Page-Tables waren korrekt). Der Voll-Flush deckt auch map/unmap/mprotect ab.
- `SyscallHandler::set_context(UserContext)` liefert dem Handler vor jedem
  Syscall den EL0-Registerstand (x0..x30, `SP_EL0`, `ELR`, `SPSR`, `TPIDR_EL0`)
  — Grundlage für `fork` (Kind-Kontext), `wait4` und den Quantum-Yield-Resume.
- Ein EL0-Fault wird mit ESR/EC/ISS/FSC, FAR, ELR, der Instruktion an ELR,
  SPSR, SP, TPIDR, SCTLR/TTBR0/VBAR und dem vollen Registerfile geloggt
  (`entry.rs::dump_fault`), damit ein ungültiger Zeiger von einem veralteten
  Instruktionsstrom unterscheidbar ist.
- `run` rettet/restauriert `ACTIVE`, `RKOS_UM_FWD` und `kernel_root`, damit ein
  `wait4` ein Kind verschachtelt starten kann; im verschachtelten Fall bleibt
  `kernel_root` der Kernel-Root (nicht der Eltern-User-Space).

## 4. Regeln

1. Keine App-ABI-VTable mehr für neue Programme – Apps sind Prozesse.
2. **Ziel:** FDs pro Prozess und `O_CLOEXEC` beim `execve` beachten;
   `SCM_RIGHTS` für fd-Weitergabe. Stand: eine globale `FileTableState`.
3. Kein UI-Wissen in Prozess-/Syscall-Schicht.
4. Fehler dürfen den Kernel nicht anhalten (`ENOSYS`/`EINVAL` zurückgeben).
5. Prozessänderungen aktualisieren dieses Dokument im selben Commit.

## 5. Tests

| Test | prüft |
|---|---|
| `crates/proc` (`cargo test`, Host) | Tabelle/PID-Recycling, Scheduler, Signale, fork/clone/wait4, execve, `/system/start`-Start, Layering – **119 Tests** |
| `crates/syscalls` (`cargo test --target x86_64-unknown-linux-gnu`) | Syscall-Tabelle, mmap/memfd, sockets/SCM_RIGHTS, RKIO-Ioctls, getdents64 – **65 Tests** |
| `crates/usermode` (`cargo test --target x86_64-unknown-linux-gnu`) | ELF-Loader, `UserSpace`/`fork_from`, Devices – **21 Tests** (4 ignored) |
| `crates/apps/terminal-shell` (`cargo test`) | Prozess-Terminal: `KEY`-Mapping (`0x8000`-Extension + Linux-Codes), Surface-Render in `SurfaceBuffer` |
| `scripts/phase-b-test.sh` (QEMU) | `/dev/fb0`-mmap, Input-Record, Schreibschutz, `execve` |
| `PROC-TEST` (QEMU) | `fork` → `execve` `/apps/proc-exit.elf` → `wait4`-Status 42 (`0x2a00`), Zombie-Reaping (`0x900`), `ENOENT` (−2), `ECHILD` (−10) – Beleg `build/proc-test2.log` |

QEMU-Belege: Testprogramme `crates/proc/testdata/{proc-fork,proc-exit}.rs`
(musl-static), Test-Paket `build/proc-test/system.rkos`, ESP
`build/esp-proc-test.img`, Log `build/proc-test.log`; DE-Start mit `de.elf` als
`/system/start` in `build/proc-de2.log`.

## 6. Besitzer

- **Conductor (`proc`)**: `crates/proc`, Kernel-Adapter `process_api.rs`,
  Prozess-Syscall-Arme in `process.rs`, dieses Dokument.
- **Gatekeeper (`syscalls`)**: Syscall-Tabelle, Argument-Marshalling.
- **Frontier (`usermode`)**: EL0-Runner, `UserSpace`, `set_context`-Hook,
  Save/Restore für spätere Preemption.
- **Vulcan (`kernel-core`)**: übrige Kernel-Anbindung (Boot, VFS/RKPK,
  Devices, übrige Syscall-Arme, Timer-IRQ).

## 7. Bekannte Lücken

1. **Preemption/Scheduler:** nur kooperativ (Blocking-Punkte + Slices); kein
   Timer-Quantum, kein SMP, Rescue-Shell erst nach PID 1. Schlaf-Deadlines
   sind implementiert (`block_sleep`/`wake_expired`, One-Shot-Timer, `wfi`);
   offen und **optional** ist nur die ASID-TLB-Optimierung (2B) – die Baseline
   zeigt, dass `vmalle1is` nicht der Flaschenhals ist.
2. **FDs pro Prozess / `O_CLOEXEC`:** fehlt; eine globale Tabelle.
3. **`clone3`, `CLONE_VM`/Threads, Child-Stack:** `ENOSYS`.
4. **Signalzustellung an EL0** (`rt_sigreturn`): fehlt; `kill` kann nur
   `sig == 0` (Liveness). Faults werden als `SIGSEGV`-Zombie verbucht.
5. **`wait4`-Feinheiten:** `rusage` wird im Kernel-Arm nicht geschrieben
   (generisch genullt, keine Zählung),
   `WUNTRACED`/`WCONTINUED` werden nicht ausgewertet, Prozessgruppen
   (`pid < -1`) → `ENOSYS`; der `/system/start`-Zombie wird beim Fallback auf
   die UART-Shell nicht gereapt.


## 8. Fehlerberichte

- EL0-Data/Instruction-Abort: `proc: EL0 fault ec=… elr=… far=…` (error) und
  `proc: pid N crashed: EL0 memory fault (code …), SIGSEGV to parent`;
  `ProcessService::kill_child` setzt `SIGSEGV`, der Prozess wird Zombie und
  vom Eltern-`wait4` mit Signalstatus geerntet. Kein Kernel-Halt.
- `execve`-Fehler: `proc: exec <pfad> failed: …` (error).
- `mmap`-Fehler: `proc: mmap failed: addr=… size=…` (error).
- Kernel-Panic: UART-Ausgabe plus `rklog`-Record
  `panic at <datei>:<zeile>: …` (level `error`, subsystem `kernel`).

Fault-Abnahme: `crates/proc/testdata/proc-fault.rs` als `/system/start`
(`build/fault-esp2.img`): Log `build/fault-test2.log` zeigt Fault, Crash,
`SIGSEGV`-Status und eine weiterlaufende UART-Shell.
