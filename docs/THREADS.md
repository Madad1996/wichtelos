# Threads (`clone`/`futex`)

Status: **Stufe 1 implementiert**, kooperativ. Threads sind EL0-Tasks mit
eigener TID, eigenem Stack und gemeinsamem Adressraum; der Kernel plant sie
über dieselbe Run-Queue wie Prozesse. Es gibt **keine Preemption**.

## 1. Modell

- Ein Thread entsteht mit
  `clone(CLONE_VM|CLONE_THREAD|CLONE_SETTLS|CLONE_CHILD_SETTID|CLONE_CHILD_CLEARTID)`
  (zusätzlich `CLONE_FS`, `CLONE_FILES`, `CLONE_SIGHAND` im App-Framework).
- `CLONE_THREAD` verlangt `CLONE_VM` und ein Exit-Signal `0`
  (`crates/proc/src/fork.rs:105-124`). Der Thread bekommt eine eigene PID/TID,
  erbt aber `tgid` und Adressraum des Leaders (`crates/kernel/kernel/src/process_api.rs:627-656`).
- Der Kernel-Slot eines Threads hat `space == None`: der `UserSpace` gehört
  dem Gruppen-Leader und wird beim Ausführen von dort ausgeliehen
  (`take_runtime`, `process_api.rs:369-380`).
- Threads werden **nicht** über `wait4` geerntet, sondern über
  `CLONE_CHILD_CLEARTID` + `futex` gejoint (`finish_child`,
  `crates/kernel/kernel/src/process.rs:1588-1610`).

## 2. App-API (`rkos-app::thread`)

Quelle: `crates/app-framework/src/thread.rs`.

| Funktion | Verhalten |
|---|---|
| `spawn(name, stack_bytes, func) -> Option<JoinHandle>` | legt Stack und Start-Record an, ruft `clone`; `None` bei Fehler |
| `JoinHandle::tid() -> i32` | TID aus `clone` |
| `JoinHandle::join(self)` | wartet per `futex(FUTEX_WAIT_PRIVATE)` auf das `ctid`-Wort |
| `current_tid() -> i32` | `gettid(2)` |
| `sleep_ms(ms)` | `nanosleep`, geklemmt auf 60 s; gibt die CPU ab |
| `now_ms() -> u64` | monotone Millisekunden (Re-Export) |

**Stack:** `spawn` allokiert `stack_bytes` (Default 64 KiB, Minimum 4 KiB,
8-Byte-gerundet) als `Vec<u64>` aus dem App-Heap, legt am oberen Ende
(`top - 16`) den Zeiger auf einen `Start`-Record ab und übergibt `sp` als
`clone`-Stack. Der Stack wird **nicht** freigegeben (`mem::forget`), weil der
App-Heap ein Bump-Allocator ist; ein Thread verbraucht ihn für seine
Lebensdauer (thread.rs:134-180).

**TLS:** Das Framework setzt `CLONE_SETTLS` mit `tls = 0`; der Kernel schreibt
`0` nach `TPIDR_EL0`. Apps dieses Frameworks brauchen keinen TLS-Block
(thread.rs:1-20, 157-166).

**Start/Exit:** Der Assembly-Trampoline ruft `clone` und springt im Kind in
`rkos_thread_entry`, das die Closure ausführt und mit `exit(0)` (NR 93)
endet – Thread-Ende, kein `exit_group` (thread.rs:57-95).

**Join:** `join` liest das `ctid`-Wort; solange es ungleich 0 ist, wartet es
mit `FUTEX_WAIT_PRIVATE`. Der Kernel setzt das Wort beim Thread-Exit auf 0 und
weckt den Joiner. `EAGAIN` (Wert hat sich zwischen Load und Wait geändert)
wird ignoriert und erneut geprüft (thread.rs:106-130). Ein gedroppter
`JoinHandle` detacht den Thread; das `ctid`-Wort bleibt absichtlich geleakt,
weil der Kernel es auch nach dem Drop noch schreiben kann.

## 3. Kernel-Seite

### 3.1 `clone` (`crates/kernel/kernel/src/process.rs::clone_process`)

- `CLONE_THREAD` ohne `CLONE_VM` → `EINVAL`.
- `stack` muss ungleich 0 und 16-Byte-aligned sein (AArch64-ABI); sonst
  `EINVAL` (process.rs:1484-1493).
- Der Kind-Kontext ist der EL0-Kontext des Elternprozesses mit `x0 = 0`,
  `sp = stack`; `CLONE_SETTLS` setzt `tpidr_el0 = tls`
  (process.rs:1494-1506).
- `thread_clone` legt den Slot mit `space: None`, `tgid` des Leaders, eigenem
  Kontext und `clear_child_tid = child_tid` an
  (`process_api.rs:627-656`).
- `CLONE_PARENT_SETTID` schreibt die TID in den Eltern-Space,
  `CLONE_CHILD_SETTID` in den gemeinsamen Space am `ctid`-Zeiger
  (process.rs:1508-1525). Ein Fehlschlag detached den Thread wieder.
- Log: `proc: thread pid <pid> -> tid <tid> (tgid <tgid>, stack <sp>, ctid <adresse>)`.

### 3.2 Scheduling

`runnable_processes` nimmt einen Slot auf, wenn er einen eigenen Space hat
**oder** ein Thread (`tgid != pid`) ist, dessen Leader einen Space besitzt
(`process_api.rs:291-315`). `take_runtime` leiht den Space des Leaders aus;
der Thread läuft mit seinem eigenen EL0-Kontext. Ein Thread, dessen Leader in
`futex`/`wait4` blockiert, bekommt also weiterhin Scheiben und kann den
Waiter wecken (process.rs:1772-1775).

### 3.3 Exit und Join

`finish_child` (`process.rs:1588-1610`):

1. schreibt `0` an `clear_child_tid` (falls gesetzt),
2. verbucht Exit/Crash,
3. weckt per `wake_futex(ctid, MAX, private=true, tgid)` alle Joiner der
   Thread-Gruppe,
4. gibt den (geteilten) `UserSpace` an die Gruppe zurück,
5. entfernt den Thread-Slot (`detach_thread`), wenn `tgid != pid`.

### 3.4 Wake-Fix für Threads

`ProcessService::wake` prüfte früher nur `slot.space.is_some()`. Threads haben
`space == None`; ein schlafender Worker (z. B. `nanosleep` im GB-Audio-Thread)
wurde dadurch nie geweckt. Der Fix macht einen Slot weckbar, wenn er einen
eigenen Space **oder** eine fremde `tgid` hat
(`process_api.rs:473-491`).

### 3.5 `futex`

`futex(FUTEX_WAIT)` vergleicht das 32-Bit-Wort (Mismatch → `EAGAIN`) und parkt
den Thread; `FUTEX_WAKE` weckt bis zu `val` Waiter. `FUTEX_PRIVATE_FLAG` wird
beachtet (Wecken nur innerhalb derselben `tgid`). Timeout → `ETIMEDOUT`
(`crates/syscalls/src/misc.rs:839-866`, `process_api.rs:750-790`). Ein
`FUTEX_WAIT` setzt `x0 = 0` bereits im Block-Kontext und ist deshalb ein
Quantum-Yield ohne PC-Rewind (process.rs:2322-2328).

## 4. Grenzen

- **Kooperativ:** kein Timer-Quantum, keine Preemption. Ein Thread muss
  blockieren (`sleep_ms`, `futex`, Socket, `ppoll`) oder der Leader muss die
  CPU abgeben, sonst laufen andere Threads nicht.
- **Kein Stack-Reclaim:** Stacks kommen aus dem Bump-Heap und werden nie
  freigegeben; 64 KiB pro langlebigem Worker einplanen.
- **Kein TLS-Block:** Das Framework nutzt `tpidr_el0 = 0`; eigene TLS-Nutzung
  müsste `CLONE_SETTLS` mit einem echten Zeiger aufrufen.
- **Keine Signale/`tgkill`:** Threads haben keine eigene Signalzustellung;
  `kill(pid, 0)` ist nur eine Liveness-Probe.
- **Join nur über `ctid`:** Es gibt kein `pthread_cancel`, kein `detach`-Flag
  und keine Rückgabe eines Thread-Ergebnisses.
- **Ein Thread-Gruppen-Space:** `CLONE_VM` ohne `CLONE_THREAD` bleibt
  `ENOSYS`; Prozesse ohne `CLONE_VM` bekommen weiterhin einen eigenen Space.

## 5. Beispiel: GameBoy-Audio

`crates/apps/gb-framework/src/audio.rs` startet einen 64-KiB-Worker
(`thread::spawn("gb-audio", STACK_BYTES, …)`), der PCM aus einem SPSC-Ring
schreibt. Der Worker wartet mit `thread::sleep_ms(1)` bzw. `sleep_ms(5)`, nie
mit einer Spin-Schleife, weil der Scheduler kooperativ ist
(audio.rs:1-10, 63-95).

## 6. Belege

- `crates/app-framework/src/thread.rs` – App-API, Stack, Flags, Join.
- `crates/kernel/kernel/src/process.rs:1471-1535` – `clone_process` Thread-Pfad.
- `crates/kernel/kernel/src/process.rs:1588-1610` – `finish_child`.
- `crates/kernel/kernel/src/process_api.rs:473-491` – Wake-Fix.
- `crates/kernel/kernel/src/process_api.rs:627-656` – `thread_clone`.
- `crates/proc/src/fork.rs:105-150` – Flag-Validierung.
- `crates/apps/gb-framework/src/audio.rs` – realer Worker.
