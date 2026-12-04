//! `no_std` trigonometry and small helpers.
//!
//! Doom stores angles as 16-bit BAM values. A 1024-entry Q15 sine table gives
//! enough precision for the software renderer and avoids pulling `libm` into
//! the freestanding app.

use crate::sin_table::SIN_TABLE;

/// `sin` of a 16-bit BAM angle.
pub fn sin_bam(angle: u16) -> f32 {
    let index = ((angle as u32) >> 6) & 1023;
    SIN_TABLE[index as usize] as f32 / 32767.0
}

/// `cos` of a 16-bit BAM angle.
pub fn cos_bam(angle: u16) -> f32 {
    sin_bam(angle.wrapping_add(0x4000))
}

/// Tangent from a BAM angle (not used for projection, but handy).
pub fn tan_bam(angle: u16) -> f32 {
    let c = cos_bam(angle);
    if c.abs() < 1.0e-6 {
        if sin_bam(angle) >= 0.0 {
            f32::MAX
        } else {
            f32::MIN
        }
    } else {
        sin_bam(angle) / c
    }
}

/// Angle in BAM units from radians (host tests / item angles).
pub fn bam_from_radians(radians: f32) -> u16 {
    let turns = radians / (core::f32::consts::PI * 2.0);
    let mut value = turns * 65536.0;
    value %= 65536.0;
    if value < 0.0 {
        value += 65536.0;
    }
    value as u16
}

/// Integer square root via Newton iteration for non-negative values.
pub fn sqrt(value: f32) -> f32 {
    if value <= 0.0 {
        return 0.0;
    }
    if !value.is_finite() {
        return value;
    }
    let mut guess = if value >= 1.0 { value } else { 1.0 };
    for _ in 0..24 {
        let next = 0.5 * (guess + value / guess);
        if (next - guess).abs() <= 1.0e-5 * guess {
            return next;
        }
        guess = next;
    }
    guess
}

/// Floor for the value ranges used by the renderer.
pub fn floor(value: f32) -> i32 {
    let truncated = value as i32;
    if value < 0.0 && value != truncated as f32 {
        truncated - 1
    } else {
        truncated
    }
}

/// Ceiling.
pub fn ceil(value: f32) -> i32 {
    let truncated = value as i32;
    if value > 0.0 && value != truncated as f32 {
        truncated + 1
    } else {
        truncated
    }
}

/// Linear interpolation.
pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Shortest signed angle difference between two BAM angles, in `(-pi, pi]`.
pub fn angle_delta(from: u16, to: u16) -> f32 {
    let delta = to.wrapping_sub(from) as i16;
    delta as f32 * (core::f32::consts::PI * 2.0 / 65536.0)
}

/// Distance from a point to a line segment in 2D.
pub fn point_segment_distance(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let dx = bx - ax;
    let dy = by - ay;
    let length_sq = dx * dx + dy * dy;
    if length_sq <= 1.0e-6 {
        return sqrt((px - ax) * (px - ax) + (py - ay) * (py - ay));
    }
    let t = (((px - ax) * dx + (py - ay) * dy) / length_sq).clamp(0.0, 1.0);
    let cx = ax + dx * t;
    let cy = ay + dy * t;
    sqrt((px - cx) * (px - cx) + (py - cy) * (py - cy))
}
