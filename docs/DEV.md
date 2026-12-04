# Entwickler-Kontext (rkos)

## Umgebung
- Rust stable ist unter `~/.cargo/bin` installiert (nicht im PATH der Shell!). Immer:
  `export PATH="$HOME/.cargo/bin:$PATH"`
- Ziele: `aarch64-unknown-uefi` (Bootloader), `aarch64-unknown-none` (Kernel). Beide installiert.
- QEMU + EDK2 AArch64 liegen lokal unter `tools/` (kein root nötig): `tools/qemu`, `tools/firmware/`.
- Repo: `/home/adrian/Rust-OS`.

## Build & Test
```bash
export PATH="$HOME/.cargo/bin:$PATH"
cd /home/adrian/Rust-OS
# Bootloader bauen (Ziel aarch64-unknown-uefi, .cargo/config.toml im Crate)
(cd crates/bootloader && cargo build --release)
# Terminal-Crate bauen (host, für schnelle Compile-Checks)
cargo build -p rkos-terminal --target x86_64-unknown-linux-gnu
# ESP bauen + booten
scripts/build-esp.sh crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi build/esp.img
python3 scripts/qemu-test.py --expect "SENTINEL" --timeout 140
```
`scripts/qemu-test.sh` bootet headless, schreibt `build/qemu-serial.log` und gibt bei Erfolg `PASS` aus.
Live-Dashboard: `http://192.168.0.93:8787/` (läuft als Hintergrundprozess).

## Harte Regeln
- `#![no_std]`, `extern crate alloc;`. Keine externen Crates in `rkos-terminal` (nur `rkos-common`).
- Ausgabe ist ASCII (Umlaute als ae/oe/ue/ss). Zeilenende immer `\r\n` (UEFI-Konsole).
- Bootloader: `uefi` 0.41 mit Features `["alloc", "global_allocator", "logger", "panic_handler"]`.
- Nur Dateien ändern, die in der jeweiligen Aufgabe als "deine Dateien" genannt sind. Fremde Module nicht umschreiben.
- Nach Änderungen immer selbst bauen und (wo möglich) in QEMU testen. Keine ungetesteten Behauptungen.
- `cargo fmt` am Ende der Arbeit.

## Wichtige uefi-rs 0.41 APIs
```rust
// Einstieg
#[entry] fn main() -> uefi::prelude::Status { uefi::helpers::init().unwrap(); ... }

// Ausgabe (innerhalb des Closures exklusiv; NICHT verschachteln mit println!)
uefi::system::with_stdout(|out| { let _ = out.output_string(uefi::cstr16!("text")); });
uefi::system::with_stdout(|out| { let _ = out.set_cursor_position(col, row); });
uefi::system::with_stdout(|out| { let _ = out.clear(); });
uefi::system::with_stdout(|out| { let _ = out.enable_cursor(true); });

// Eingabe (pollend)
uefi::system::with_stdin(|inp| match inp.read_key() {
    Ok(Some(uefi::proto::console::text::Key::Printable(c))) => { /* char::from(c) */ }
    Ok(Some(uefi::prelude::Key::Special(sc))) => { /* sc == ScanCode::UP etc. */ }
    _ => {}
});
// Hinweis: der benötigte Typpfad ist `uefi::proto::console::text::{Key, ScanCode}`.
```

## Workspace-Struktur (wichtig!)
Die Root-`Cargo.toml` ist nur fuer `crates/common` zustaendig. Alle anderen Crates sind
**eigenstaendige Builds** mit eigener `.cargo/config.toml`:

| Verzeichnis | Befehl | Ziel |
|---|---|---|
| `crates/common` | `cargo build -p rkos-common` (Root) | Host |
| `crates/terminal` | `cd crates/terminal && cargo test` | Host (Tests) |
| `crates/bootloader` | `cd crates/bootloader && cargo build --release` | `aarch64-unknown-uefi` |
| `crates/kernel/kernel` | `cd crates/kernel/kernel && cargo build --release` | `aarch64-unknown-none` |
| `crates/kernel/kernel-boot` | `cd crates/kernel/kernel-boot && cargo build --release` | `aarch64-unknown-none` |

`cargo build -p rkos-terminal` vom Root schlaegt deshalb fehl — das ist gewollt, nicht kaputt.

## RAM-Größe

Standard ist **4 GiB** (`-m 4096`), überschreibbar per Umgebung:

```bash
RKOS_RAM=2048 scripts/run-qemu.sh            # QEMU direkt
RKOS_VM_RAM=2048 python3 dashboard/server.py # Browser-VM
```

Der Kernel erkennt die RAM-Größe **dynamisch**:
1. UEFI-Pfad: aus der `BootInfo`-Memory-Map des Bootloaders (Conventional-Regionen),
2. Direktboot (`-kernel`): aus dem Device Tree (`arch::fdt`), den QEMU in `x0` übergibt,
3. Fallback: 1 GiB.

Danach baut die MMU ihre Identity-/High-Half-Map passend (2-MiB-Sections, so viele
L2-Tabellen wie nötig) und `fetch` zeigt `RAM: <n> MiB`.
