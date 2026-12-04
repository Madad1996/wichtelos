# rkos – ein Betriebssystem in Rust für AArch64 (ARM64)

**Ziel:** Ein eigenständiges, bootfähiges Betriebssystem in Rust für 64-bit-ARM (ARMv8-A / AArch64),
bootbar in QEMU `virt` mit EDK2-UEFI-Firmware. Kein Linux, kein POSIX – eigene Bootkette, eigener
Kernel, eigene Shell.

> Hinweis zur Zielarchitektur: „ARM 54 Bit“ gibt es nicht. Umgesetzt ist **ARM64 / AArch64**
> (64-bit-Adressen, 48-bit VA bei 4-Level-Paging).

## Build & Run

```bash
export PATH="$HOME/.cargo/bin:$PATH"
scripts/setup-qemu.sh                    # 1. einmalig: QEMU + EDK2-Firmware nach tools/
(cd crates/bootloader && cargo build --release) && \
(cd crates/kernel/kernel-boot && cargo build --release)   # Bootloader + Kernel bauen
scripts/build-esp.sh crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi  # 2. ESP bauen
scripts/run-qemu.sh                      # 3. starten (Beenden: Strg+A, X)
```

Details zu Workspaces, Tests und Images: [docs/BUILD.md](docs/BUILD.md).

## Live-Dashboard

`http://192.168.0.93:8787/` zeigt Fortschritt, Aufgaben der Subagents, Ereignis-Log und ein
Live-Bild des QEMU-Bildschirms (SSE, keine Abhängigkeiten).

## Was ist schon da?

- **Phase 0:** Reproduzierbare Toolchain (Rust stable, `aarch64-unknown-uefi`/`-none`), lokales
  QEMU + EDK2-AArch64, FAT-ESP-Builder, headless QEMU-Testrunner, Live-Dashboard.
- **Phase 1:** UEFI-Bootloader mit interaktivem Terminal (Line-Editor, History, Tab-Completion,
  18 Shell-Kommandos, RAMFS) — 34 Unit- + 24 Integrationstests grün, im Browser bedienbar.
- **Phase 2:** Bare-Metal-Kernel: 4-Level-MMU (48-bit VA, High-Half-Alias), Exception-Vektoren
  mit Register-Dump, 20 MiB Heap, ARM Generic Timer, Kernel-Shell über PL011 — alles in QEMU grün.
- **Browser:** QEMU läuft live im Dashboard (noVNC/WebSocket), Tastatur funktioniert.
- **Phase 3+:** GIC/Timer-IRQs, virtio-blk, VFS, Syscalls, EL0-Userland.

Details: [docs/PLAN.md](docs/PLAN.md), [docs/DEV.md](docs/DEV.md).

## Lizenz

MIT (siehe [LICENSE](LICENSE)).
