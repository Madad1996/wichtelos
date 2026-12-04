# Third-party code and assets

rkos itself is MIT-licensed (see `LICENSE`). The Doom port adds the following
third-party material. No WAD is committed to the repository.

## rust-doom (MIT)

Parts of the WAD directory reader, the map structures and the BSP shell are
ported from / modelled after [rust-doom](https://github.com/cristicbz/rust-doom):

```
The MIT License (MIT)

Copyright (c) 2014 Cristian Coban

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
THE SOFTWARE.
```

The OpenGL/glium renderer of rust-doom is **not** used; `crates/doom/src/render.rs`
is an independent software rasterizer written for rkos.

## Freedoom (BSD-3-Clause)

`roms/freedoom1.wad` (downloaded separately, git-ignored) and the generated
E1M1 subset in the system package are from the
[Freedoom project](https://freedoom.github.io/), version 0.13.0:

```
Copyright © 2001-2024 Contributors to the Freedoom project. All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

  * Redistributions of source code must retain the above copyright notice,
    this list of conditions and the following disclaimer.
  * Redistributions in binary form must reproduce the above copyright
    notice, this list of conditions and the following disclaimer in the
    documentation and/or other materials provided with the distribution.
  * Neither the name of the Freedoom project nor the names of its
    contributors may be used to endorse or promote products derived from
    this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS “AS IS”
AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT OWNER OR CONTRIBUTORS BE
LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR
CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF
SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN
CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE)
ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE
POSSIBILITY OF SUCH DAMAGE.
```

Full text: `third_party/freedoom-COPYING.txt`.

The Freedoom IWAD is a game asset, not source code; it is downloaded by the
developer (`docs/DOOM.md`) and never committed. `scripts/make-doom-wad.py`
produces a small E1M1-only IWAD for the bootable package because the
bootloader rejects packages above 16 MiB.

## rkos graphic assets

The HUD uses the existing `rkos-gfx` 8x16 "Modern DOS 8x16" bitmap font
(CC0/MIT, see `crates/gfx/src/font.rs`). No additional font is bundled.


## Image decoding (`crates/image`)

Wallpapers are decoded and scaled by `rkos-image`. The decoders are pure Rust,
`no_std` + `alloc` when their `std` feature is disabled, and are linked into
the freestanding `de.elf`:

| Crate | Version | License | Use |
|---|---|---|---|
| [`zune-png`](https://crates.io/crates/zune-png) | 0.5.2 | MIT OR Apache-2.0 OR Zlib | PNG decoding |
| [`zune-jpeg`](https://crates.io/crates/zune-jpeg) | 0.5.15 | MIT OR Apache-2.0 OR Zlib | JPEG decoding |
| [`zune-core`](https://crates.io/crates/zune-core) | 0.5.4 | MIT OR Apache-2.0 OR Zlib | shared byte reader, colours, options |
| [`zune-inflate`](https://crates.io/crates/zune-inflate) | 0.2.54 | MIT OR Apache-2.0 OR Zlib | DEFLATE for PNG |
| [`simd-adler32`](https://crates.io/crates/simd-adler32) | 0.3.10 | MIT | Adler-32 checksum |

`crates/image` is MIT like the rest of rkos; no decoder source was copied into
the repository. Host tests additionally use the `png`, `jpeg-encoder` and
`crc32fast` crates (MIT/Apache-2.0); they are `dev-dependencies` only and never
part of the DE or app binaries.

## Wallpaper images (`assets/wallpapers/`)

`berge.png`, `sonnenuntergang.png`, `raster.png` and `wald.jpg` were generated
for rkos by `scripts/make-wallpapers.py` (Pillow). They are original,
MIT-licensed artwork, not third-party material, and each is well below 200 KiB.
