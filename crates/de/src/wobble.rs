//! Cheap jelly-wobble physics for the desktop windows (no GPU, no alloc).
//!
//! A window carries [`SEGMENTS`] horizontal springs over its height. Dragging
//! feeds pointer deltas into the springs (stronger at the bottom, which lags
//! behind), releasing lets them settle under-damped in ~0.5 s. Rendering asks
//! [`Wobble::row_shift`] for the per-row horizontal offset and only shifts the
//! window rectangle.

/// Spring segments over the window height.
pub const SEGMENTS: usize = 10;
/// Hard clamp for the visible per-row shift (no path may exceed this).
pub const MAX_SHIFT: i32 = 200;

#[derive(Clone, Copy, Debug)]
pub struct Wobble {
    offsets: [f32; SEGMENTS],
    velocities: [f32; SEGMENTS],
    /// User-facing strength scale: `0.0` = off, `1.5` = normal,
    /// `5.0` = extreme (values above `5.0` are clamped).
    strength: f32,
    /// Vertical compression in pixels while a window is pressed against the
    /// taskbar (positive = squeezed, the bottom edge moves up).
    squash: f32,
    /// Velocity of the vertical squash spring.
    squash_velocity: f32,
}

impl Default for Wobble {
    fn default() -> Self {
        Self::new()
    }
}

impl Wobble {
    pub const fn new() -> Self {
        Self {
            offsets: [0.0; SEGMENTS],
            velocities: [0.0; SEGMENTS],
            strength: 1.0,
            squash: 0.0,
            squash_velocity: 0.0,
        }
    }

    /// Set the effect strength (`0.0` = off, `1.5` = normal, up to `11.0`).
    ///
    /// The scale multiplies the drag impulse; the visible per-row shift is
    /// capped per step (2/4/6/10 px, never above [`MAX_SHIFT`]). Turning the
    /// effect off immediately stops every spring.
    pub fn set_strength(&mut self, scale: f32) {
        let scale = if scale.is_finite() {
            scale.clamp(0.0, 11.0)
        } else {
            0.0
        };
        self.strength = scale;
        if scale <= 0.0 {
            self.reset();
        }
    }

    /// Current strength scale.
    pub fn strength(&self) -> f32 {
        self.strength
    }

    /// Maximum visible vertical compression in pixels for the current
    /// strength (12 px at `extreme`, up to 60 px at `maximum`).
    fn squash_limit(&self) -> f32 {
        (12.0 * self.strength / 5.0).clamp(0.0, 60.0)
    }

    /// Squeeze the window against an obstacle.
    ///
    /// `penetration_px` is how far the drag would push the window past the
    /// workspace edge. The impulse feeds a vertical spring that compresses the
    /// window from the bottom and swings back under-damped.
    pub fn collide(&mut self, penetration_px: f32) {
        if self.strength <= 0.0 || !penetration_px.is_finite() || penetration_px <= 0.0 {
            return;
        }
        // More strength means a harder hit; the penetration is clamped so a
        // pointer thrown far past the edge does not explode the spring.
        let gain = 6.0 * (self.strength / 3.0).clamp(0.5, 2.0);
        let penetration = penetration_px.clamp(0.0, 120.0);
        // Immediate compression so the first frame already shows the dent ...
        self.squash = (self.squash + penetration * 0.35 * (self.strength / 3.0).clamp(0.5, 2.0))
            .min(self.squash_limit() * 1.2);
        // ... plus the velocity that makes it swing back.
        self.squash_velocity += penetration * gain;
    }

    /// Normalised vertical compression (`0.0` = rest, `1.0` = maximum).
    pub fn squash(&self) -> f32 {
        // Below half a pixel the dent is invisible and counts as rest, like
        // the horizontal springs.
        if self.squash.abs() < 0.5 {
            return 0.0;
        }
        (self.squash / self.squash_limit().max(1.0)).clamp(0.0, 1.0)
    }

    /// Visible vertical compression in pixels (`0.0` = rest).
    pub fn vertical_offset(&self) -> f32 {
        if self.squash < 0.5 {
            return 0.0;
        }
        self.squash.clamp(0.0, self.squash_limit())
    }

    /// Visible shift limit in pixels for the current strength.
    ///
    /// The eight steps split the hard [`MAX_SHIFT`] cap:
    /// light 4, normal 8, strong 12, extreme 20, wild 60, mega 120,
    /// maximum 200 px.
    fn max_shift(&self) -> i32 {
        if self.strength <= 0.0 {
            0
        } else if self.strength <= 1.0 {
            4
        } else if self.strength <= 2.0 {
            8
        } else if self.strength <= 4.0 {
            12
        } else if self.strength <= 5.5 {
            20
        } else if self.strength <= 7.5 {
            60
        } else if self.strength <= 9.5 {
            120
        } else {
            MAX_SHIFT
        }
    }

    /// `true` while any spring still moves.
    pub fn is_active(&self) -> bool {
        self.strength > 0.0
            && (self.offsets.iter().any(|offset| offset.abs() >= 0.5)
                || self.velocities.iter().any(|velocity| velocity.abs() >= 0.5)
                || self.squash.abs() >= 0.5
                || self.squash_velocity.abs() >= 0.5)
    }

    pub fn is_resting(&self) -> bool {
        !self.is_active()
    }

    /// Pointer delta (px) while dragging.
    ///
    /// The springs **lag behind** the pointer: dragging right (`delta > 0`)
    /// pushes the lower segments left first, and vice versa. The bottom has
    /// the larger weight, so it trails the most.
    pub fn impulse(&mut self, delta: f32) {
        if self.strength <= 0.0 {
            return;
        }
        let delta = -delta * self.strength;
        for index in 0..SEGMENTS {
            let weight = (index + 1) as f32 / SEGMENTS as f32;
            self.velocities[index] += delta * weight;
        }
    }

    /// Advance the springs by `dt` seconds; returns whether still active.
    pub fn update(&mut self, dt: f32) -> bool {
        const K: f32 = 140.0;
        const D: f32 = 12.0;
        if self.strength <= 0.0 {
            self.reset();
            return false;
        }
        // Higher strengths swing noticeably softer (less damping), which
        // gives several visible overshoots, while still settling in ~1.2 s.
        let damping = D - 0.9 * (self.strength - 1.0).clamp(0.0, 4.0);
        for index in 0..SEGMENTS {
            let acceleration = -K * self.offsets[index] - damping * self.velocities[index];
            self.velocities[index] += acceleration * dt;
            self.offsets[index] += self.velocities[index] * dt;
            if self.offsets[index].abs() < 0.05 && self.velocities[index].abs() < 0.05 {
                self.offsets[index] = 0.0;
                self.velocities[index] = 0.0;
            }
        }
        // Vertical squash spring (same tuning, slightly stronger snap so the
        // window visibly springs back from the taskbar).
        let acceleration = -K * self.squash - damping * self.squash_velocity;
        self.squash_velocity += acceleration * dt;
        self.squash += self.squash_velocity * dt;
        if self.squash.abs() < 0.05 && self.squash_velocity.abs() < 0.05 {
            self.squash = 0.0;
            self.squash_velocity = 0.0;
        }
        self.is_active()
    }

    /// Raw spring offset of one segment (tests/diagnostics).
    pub fn segment_offset(&self, index: usize) -> f32 {
        self.offsets[index.min(SEGMENTS - 1)]
    }

    pub fn reset(&mut self) {
        self.offsets = [0.0; SEGMENTS];
        self.velocities = [0.0; SEGMENTS];
        self.squash = 0.0;
        self.squash_velocity = 0.0;
    }

    /// Horizontal shift for one row.
    ///
    /// The window moves as one body: the lagging bottom spring gives every row
    /// a shared offset (so frame, title bar and client swing together), and the
    /// row-local `(row/height)^2` term adds the trailing lag towards the bottom.
    /// The result is clamped to the strength limit.
    pub fn row_shift(&self, row: i32, height: i32) -> i32 {
        if !self.is_active() || height <= 1 || row < 0 || row >= height {
            return 0;
        }
        let t = (row as f32 / (height - 1) as f32).min(1.0);
        // (row/height)^1.5 approximated by t*t (no libm in no_std).
        let lag = t * t;
        let index = ((t * (SEGMENTS - 1) as f32) as usize).min(SEGMENTS - 1);
        // 40 % of the bottom spring moves the whole window (frame + title bar),
        // the rest is the row-local lag that makes the lower edge trail.
        let body = self.offsets[SEGMENTS - 1] * 0.4;
        let shift = (body + self.offsets[index] * lag) as i32;
        let limit = self.max_shift();
        shift.clamp(-limit, limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settle(mut wobble: Wobble) -> Wobble {
        for _ in 0..60 {
            if !wobble.update(0.01) {
                break;
            }
        }
        wobble
    }

    #[test]
    fn impulse_swings_lower_more_than_upper() {
        let mut wobble = Wobble::new();
        wobble.impulse(12.0);
        for _ in 0..10 {
            wobble.update(0.01);
        }
        let top = wobble.segment_offset(0).abs();
        let bottom = wobble.segment_offset(SEGMENTS - 1).abs();
        assert!(bottom > top, "bottom {bottom} must exceed top {top}");
        assert!(wobble.row_shift(399, 400).abs() <= MAX_SHIFT);
    }

    #[test]
    fn settles_under_damped_within_half_a_second() {
        let mut wobble = Wobble::new();
        wobble.impulse(20.0);
        assert!(wobble.is_active());
        let mut overshoot = false;
        let mut previous = 0.0f32;
        for _ in 0..60 {
            wobble.update(0.01);
            let current = wobble.segment_offset(SEGMENTS - 1);
            if previous != 0.0 && current.signum() != previous.signum() {
                overshoot = true;
            }
            previous = current;
        }
        assert!(overshoot, "under-damped spring must overshoot");
        assert!(wobble.is_resting(), "settles after ~0.6 s");
    }

    #[test]
    fn impulse_direction_follows_drag() {
        let mut wobble = Wobble::new();
        wobble.impulse(10.0);
        wobble.update(0.016);
        assert!(
            wobble.segment_offset(SEGMENTS - 1) < 0.0,
            "dragging right must leave the bottom behind to the left"
        );
        wobble.reset();
        wobble.impulse(-10.0);
        wobble.update(0.016);
        assert!(
            wobble.segment_offset(SEGMENTS - 1) > 0.0,
            "dragging left must leave the bottom behind to the right"
        );
    }

    #[test]
    fn strength_scales_the_shift_and_off_is_silent() {
        fn peak(strength: f32) -> i32 {
            let mut wobble = Wobble::new();
            wobble.set_strength(strength);
            wobble.impulse(100.0);
            let mut best = 0;
            for _ in 0..80 {
                wobble.update(0.01);
                best = best.max(wobble.row_shift(399, 400).abs());
            }
            best
        }
        assert_eq!(peak(0.0), 0, "off must not move");
        let light = peak(0.8);
        let normal = peak(1.5);
        let strong = peak(3.0);
        let extreme = peak(5.0);
        assert!(light >= 2 && light <= 4, "light peak {light}");
        assert!(normal >= 6 && normal <= 8, "normal peak {normal}");
        assert!(strong >= 10 && strong <= 12, "strong peak {strong}");
        assert!(extreme >= 16 && extreme <= 20, "extreme peak {extreme}");
        assert!(light < normal && normal < strong && strong < extreme);
        assert!(extreme <= MAX_SHIFT);
        // No row may ever exceed the hard cap, whatever the impulse.
        let mut huge = Wobble::new();
        huge.set_strength(5.0);
        huge.impulse(10_000.0);
        for _ in 0..40 {
            huge.update(0.016);
            for row in 0..400 {
                assert!(huge.row_shift(row, 400).abs() <= MAX_SHIFT);
            }
        }
        // Extreme still comes to rest in about a second.
        let mut wobble = Wobble::new();
        wobble.set_strength(5.0);
        wobble.impulse(100.0);
        for _ in 0..130 {
            if !wobble.update(0.01) {
                return;
            }
        }
        panic!("extreme did not settle within 1.3 s");
    }

    #[test]
    fn collide_squeezes_and_recovers() {
        let mut wobble = Wobble::new();
        wobble.set_strength(5.0);
        wobble.collide(6.0);
        assert!(wobble.squash() > 0.0, "collision must squeeze");
        assert!(wobble.vertical_offset() > 0.0);
        for _ in 0..120 {
            if !wobble.update(0.01) {
                break;
            }
        }
        assert!(wobble.is_resting(), "squash must settle within ~1.2 s");
        assert_eq!(wobble.squash(), 0.0);
        assert_eq!(wobble.vertical_offset(), 0.0);

        wobble.collide(10.0);
        for _ in 0..3 {
            wobble.update(0.016);
        }
        assert!(wobble.squash() > 0.0);
        wobble.reset();
        assert!(wobble.is_resting());
        assert_eq!(wobble.squash(), 0.0);
    }

    #[test]
    fn reset_zeroes_everything() {
        let mut wobble = Wobble::new();
        wobble.impulse(15.0);
        wobble.update(0.02);
        wobble.reset();
        assert!(wobble.is_resting());
        assert_eq!(wobble.row_shift(200, 400), 0);
    }
}
