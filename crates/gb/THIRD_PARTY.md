# Third-party components in `rkos-gb`

## mizu-core 1.3.0 (MIT)

- Source: <https://github.com/Amjad50/mizu>
- Crate: `mizu-core` 1.3.0, vendored commit `ece2c0d40e1f2984a258410b6a6188418cd3e1c6`
- License: MIT, see [`LICENSE-MIZU`](LICENSE-MIZU)
- Vendored into: [`src/core/`](src/core/)

The emulation core was copied from the crate tarball and adapted for
`no_std` + `alloc` on AArch64. The public wrapper (`src/api.rs`) is new rkos
code, not upstream.

### Changes against upstream

- `#![no_std]`, `extern crate alloc`; `std::rc` / `std::cell` replaced by
  `alloc::rc` / `core::cell`; `std::fmt`, `std::ops`, `std::mem`,
  `std::convert`, `std::cmp` replaced by their `core` equivalents.
- Removed file-backed cartridge loading (`File`, `Path`, `PathBuf`), save-file
  persistence (`Drop`/SRAM writes), SHA-256 cartridge hashes and zstd
  save-states (`GameBoy::save_state` / `load_state`, `save_error.rs`).
- Removed `save_state`, `sha2`, `zstd`, `byteorder`, `thiserror`,
  `fixed-vec-deque` and `bitflags` dependencies. `bitflags` was replaced by
  the small macro in [`src/bitflags.rs`](src/bitflags.rs); `FixedVecDeque`
  became `alloc::collections::VecDeque`; MBC3 RTC time comes from
  [`src/rtc.rs`](src/rtc.rs) instead of `SystemTime`.
- `Cartridge::from_bytes(Vec<u8>)` replaces the path-based builder. The ROM
  header is validated before indexing, so malformed images return
  `CartridgeError` instead of panicking.
- Serial transfers are captured (`Serial::take_output`) for test-ROM output;
  the `GameBoy` wrapper exposes `serial_output()`.
- `Wram.data` and `Ppu.vram` are boxed so the emulator state fits on the
  kernel stack (50 KiB -> 1.2 KiB); the APU no longer accumulates `f32`
  sample buffers (no audio output in phase 1). `clock_for_frame` has a
  per-frame instruction budget and stops on an illegal opcode.
- The upstream test suite (which needs external test ROMs on disk) was
  removed; `rkos-gb` has its own host tests in `tests/`.

## Test ROMs (not part of the emulator)

### Tobu Tobu Girl (`testdata/tobu.gb`, 256 KiB)

- Source: <https://github.com/SimonLarsen/tobutobugirl>
- Binary: Homebrew Hub / gbdev database,
  <https://github.com/gbdev/database/tree/master/entries/tobutobugirl>
- SHA-1: `8a8f3c1f21f903ea5a7df8fc8b0a6aa5a602e150`
- Code: MIT (see [`testdata/LICENSE-TOBU`](testdata/LICENSE-TOBU))
- Artwork/audio assets: CC BY 4.0, Tangram Games
  (<https://creativecommons.org/licenses/by/4.0/>)
- Used as the end-to-end ROM (`/roms/tobu.gb`); the binary is deliberately
  **not** committed. Fetch it locally into `testdata/tobu.gb` (see Source);
  the tobu tests skip when the file is absent.

### dmg-acid2 (`testdata/dmg-acid2.gb`, 32 KiB)

- Source: <https://github.com/mattcurrie/dmg-acid2>
- Release: v1.0
- SHA-1: `e04b6f1b754fca299bea97fc54d00763a6f6b3ef`
- License: MIT, see [`testdata/LICENSE-DMG-ACID2`](testdata/LICENSE-DMG-ACID2)
- Used as a PPU smoke test (renders the 160x144 test screen).
