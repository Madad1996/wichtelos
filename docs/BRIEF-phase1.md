# Phase 1 – UEFI-Bootloader mit Terminal

Ziel: In QEMU bootet `\EFI\BOOT\BOOTAA64.EFI`, zeigt einen Banner und ein interaktives
Terminal mit Line-Editor, Shell und RAMFS-Dateien. Getestet über `scripts/qemu-test.sh`.

## Architektur
```
crates/bootloader/src/main.rs  -> UEFI-Einstieg, baut UefiTextIo, startet Session
crates/bootloader/src/console.rs -> impl TextIo (stdout/stdin, Escapes filtern)
crates/terminal/src/*          -> plattformunabhängig: io-Definition, line, shell, commands, ramfs
crates/common                  -> BootInfo/ABI (wird Phase 2 genutzt)
```
Kontrakt (bereits vorhanden, nicht ändern):
- `terminal::io::{TextIo, Key}` – `write(&[u8])`, `poll_key() -> Option<Key>`, `uptime_ms()`.
- `terminal::Session::new(&mut impl TextIo, ShellContext)` + `.run() -> !`.
- `terminal::{LineEditor, Shell, ShellContext, RamFs}`.
