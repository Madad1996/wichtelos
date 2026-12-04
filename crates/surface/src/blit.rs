//! Damage-only compositing: copy the changed region of a surface's shared
//! buffer into the desktop framebuffer.

use rkos_gfx::Framebuffer;

use crate::wire::Rect;

/// Copy `damage` (clipped to the surface) from `pixels` into `fb`.
///
/// * `dest` - window client origin in screen coordinates,
/// * `width`/`height` - surface size in pixels,
/// * `stride` - buffer stride in pixels (>= width),
/// * `pixels` - the mapped `XRGB8888` buffer (stride * height entries).
///
/// Returns the number of copied pixels. Rows outside the damage and pixels
/// outside the surface are never touched.
pub fn blit_damage(
    fb: &mut Framebuffer,
    dest: (i32, i32),
    width: u32,
    height: u32,
    stride: u32,
    pixels: &[u32],
    damage: Rect,
) -> usize {
    let Some(damage) = damage.clip(width, height) else {
        return 0;
    };
    let mut copied = 0usize;
    for row in 0..damage.h {
        let source_y = (damage.y as u32 + row) as usize;
        let target_y = dest.1 + damage.y + row as i32;
        if target_y < 0 {
            continue;
        }
        let row_start = source_y * stride as usize;
        for column in 0..damage.w {
            let source_x = (damage.x as u32 + column) as usize;
            let target_x = dest.0 + damage.x + column as i32;
            if target_x < 0 {
                continue;
            }
            let Some(&pixel) = pixels.get(row_start + source_x) else {
                return copied;
            };
            if fb.set_pixel(target_x, target_y, rkos_gfx::Color::from_rgb32(pixel)) {
                copied += 1;
            }
        }
    }
    copied
}
