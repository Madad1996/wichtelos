# rkos-gfx

Dependency-free 2D framebuffer graphics for the rkos AArch64 kernel. The crate
is `no_std` (+ `alloc`) in the kernel and uses `std` only for the host tests and
the render example.

## Features

- `Framebuffer` over a raw pointer with width, height, `stride_px` and
  `PixelFormat` (`Rgb32` / `Bgr32` / `Rgb565`)
- pixel get/set, `clear`, `fill_rect`, Bresenham `draw_line` with exact
  clipping, `draw_circle`, `blit`, `scroll_up`
- embedded 8x16 ASCII font (`font::FONT_8X16`, 0x20..=0x7E) with scaled
  `draw_char` / `draw_text`
- `draw_bitmap` for RGB565 and RGBA8888 (alpha blending)
- every draw call clips instead of panicking - including extreme coordinates
  such as `i32::MIN`

## Host tests and example

```bash
cd crates/gfx
cargo test                      # 11 unit tests, offscreen framebuffer
cargo run --example render      # writes target/render.ppm (640x480)
```

The test suite also writes `target/gfx-test.ppm` so the rendered scene can be
inspected without extra tooling:

```bash
magick target/gfx-test.ppm /tmp/gfx-test.png
```

## Usage

```rust
use rkos_gfx::{Color, Framebuffer, PixelFormat};

// SAFETY: `pixels` must point to width*height valid pixels and stay alive.
let mut fb = unsafe {
    Framebuffer::new(pixels.as_mut_ptr(), 640, 480, 640, PixelFormat::Rgb32)
}.unwrap();

fb.clear(Color::hex(0x101820));
fb.fill_rect(24, 24, 200, 120, Color::hex(0x204060));
fb.draw_text(32, 32, "rkos graphics", Color::hex(0x3dff8b));
fb.draw_circle(400, 200, 80, Color::CYAN);
```

## Kernel integration

The kernel uses [`rkos_gfx::Framebuffer`] on top of the QEMU `ramfb` device in
`crates/kernel/kernel/src/drivers/ramfb.rs`; `gfx_demo` paints the status screen
after MMU/heap bring-up. QEMU is started with `-device ramfb` (see
`dashboard/vm.py` and `scripts/qemu-kernel-gfx-test.sh`).

Note that the ramfb configuration is written through the fw_cfg **DMA**
interface and that QEMU reads its fields **big endian** (the byte order of
`etc/ramfb` differs from the usual little-endian guest data - verified against
QEMU's `hw/display/ramfb.c`). See the driver module documentation for details.

## Font licence

The embedded 8x16 font is "Modern DOS 8x16" by Jayvee Enaguas, released under
CC0 1.0 (public domain dedication). The bitmap arrays were taken from the
[PC Face](https://github.com/susam/pcface) project (`out/moderndos-8x16`,
available under MIT or CC0).
