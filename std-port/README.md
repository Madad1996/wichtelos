# rkos `std`-Port

Ziel: **`std` für rkos** — ein normales Rust-Programm mit `fn main()`,
`println!`, `Vec`, `String`, `format!`, `std::env::args`, `std::fs`,
`std::process`, `std::thread` und `std::net` baut und läuft als EL0-Prozess
auf `aarch64-rkos`, ohne libc.

Der Port ist ein **Overlay über den `rust-src`-Baum**: `library/std` bleibt
unverändert, wir ergänzen `library/std/src/sys/pal/rkos/` und je eine
`target_os = "rkos"`-Verzweigung in den `cfg_select!`-Dispatchern der
Subsysteme. Nichts am Kernel wird dafür geändert; fehlende Syscalls stehen
als Anforderung in [`docs/STD-PORT.md`](../docs/STD-PORT.md).

## Inhalt

| Pfad | Zweck |
|---|---|
| `targets/aarch64-rkos.json` | Target-Spec (`os: "rkos"`, panic=abort, statisch, `singlethread` M1) |
| `patches/std/…` | Overlay über `library/std/src/…` (volle Dateien, Pfade gespiegelt) |
| `patches-core/…` | Nur der std-core-Anteil (alloc/args/env/stdio/os/io-error), für `build-std.sh --core` |
| `probe/` | Minimale `std`-Binary als Build-Gate |
| `rust/library/` | generierter, gepatchter rust-src (nicht eingecheckt) |
| `toolchain/` | private, hardgelinkte nightly-Kopie (nicht eingecheckt) |
| `dev/`, `dev-thread/`, `host-tests/`, `net-probe/` | Host-Tests der Workstreams (Mock-Syscalls) |
| `evidence/` | QEMU-Serial-Log + gerenderter Beleg |

## Bauen

```bash
# 1. std + Build-Gate (installiert nightly + rust-src beim ersten Mal)
scripts/build-std.sh

# nur der std-core-Anteil (ohne fs/time/net/thread-Overlays)
scripts/build-std.sh --core

# 2. eine std-App gegen den Port bauen
scripts/build-std-app.sh crates/apps/std-hello/Cargo.toml --features std

# 3. kompletter App-Build (inkl. std-hello.elf im System-Paket)
scripts/build-apps.sh

# 4. End-to-End-Beweis in QEMU
scripts/std-hello-test.sh
```

Voraussetzungen: `rustup`, Netz für den einmaligen crates.io-Index
(`libc`, `hashbrown`, … als std-Dependencies), `qemu` in `tools/`,
`mkfs.vfat`/`mcopy` für das ESP.

## Build-Pipeline im Detail

1. **Nightly + rust-src** sicherstellen (`rustc +nightly --print sysroot`,
   sonst `rustup toolchain install nightly --component rust-src`).
2. **Private Toolchain-Kopie** `std-port/toolchain/` per `cp -al` (Hardlinks,
   ~0,1 s, kein zusätzlicher Plattenplatz). Die echte rustup-Installation
   wird nie verändert.
3. **Gepatchter rust-src** `std-port/rust/library/`: frische Kopie des
   Sysroot-`library/`, dann Overlay. Der Sysroot-Pfad der privaten Kopie wird
   per Symlink auf diesen Baum gezeigt — genau dort sucht
   `cargo -Z build-std`.
4. **`rkos-sys` vendoren**: `crates/rkos-sys` → `library/rkos-sys`, als
   Workspace-Member + `std`-Dependency eingetragen. Über den
   `rustc-std-workspace-core`-Shim (Mechanismus von `hashbrown`/`libc`,
   Feature `rustc-dep-of-std`) findet auch `rkos-sys` das für rkos gebaute
   `core`.
5. **Overlay anwenden**: `patches/std/sys/pal/rkos/…` → `library/std/src/sys/pal/rkos/…`,
   `patches/std/rt.rs` → `library/std/src/rt.rs` usw. Timestamps werden nicht
   erhalten, damit Cargo die Änderung sieht.
6. **Bauen**: `cargo rustc -Z build-std=std,panic_abort
   -Z build-std-features=compiler-builtins-mem --target aarch64-rkos.json`.
   `compiler-builtins-mem` liefert `memcpy/memmove/memset/memcmp`;
   `strlen` stellt `rkos-sys` bereit.
7. **Linken**: pro App `-T app.ld --entry=_start` (Slot `0x6000_0000`), statisch,
   `--no-rosegment`, `--build-id=none`.

Ein Patch-Hash (`std-port/rust/.rkos-patch-hash`) verhindert das Neukopieren
und Neuübersetzen, solange sich Patches + Toolchain nicht ändern.

## Was gebaut ist

- `crates/rkos-sys`: libc-freie Raw-Syscall-Schicht (write/read/openat/close/
  mmap/munmap/brk/exit/clock_gettime/nanosleep/futex/clone/sched_yield/…),
  `Errno`, ABI-Konstanten, Host-Mock.
- PAL: `alloc` (System-Allocator über `mmap`/`munmap`), `args`/`env` (Initial-
  Stack), `stdio` (fd 0/1/2), `os`/`exit`, `common` (init/cleanup/abort),
  `io_error`; dazu die Workstream-Module `fs`, `time`, `process`, `random`,
  `net`, `termios`, `thread`, `sync`, `thread_local`.
- `crates/apps/std-hello`: normales `fn main()`-Programm mit
  `println!`/`Vec`/`String`/`format!`/`std::env::args`, gebaut mit
  `--features std`, läuft als `/system/start` in QEMU.

## Öffentliche API des Ports

`std` selbst bleibt die öffentliche API; der Port fügt **keine** neuen
öffentlichen Items hinzu. Die einzige Erweiterung ist
`std::rt::lang_start` als `pub` (nightly 1.102 hat es privat gemacht), damit
ein `_start` in einer App `argc`/`argv` an die Runtime übergeben kann:

```rust
#![feature(restricted_std, rt)]
fn main() { println!("hello"); }
#[no_mangle]
pub unsafe extern "C" fn _start() -> ! {
    let sp: usize; core::arch::asm!("mov {}, sp", out(reg) sp, options(nomem, nostack));
    let argc = *(sp as *const isize);
    let argv = (sp + 8) as *const *const u8;
    std::process::exit(std::rt::lang_start::<()>(main, argc, argv, 0) as i32)
}
```

`restricted_std` ist für jedes unbekannte Target Pflicht; `rt` für den
`lang_start`-Aufruf.
