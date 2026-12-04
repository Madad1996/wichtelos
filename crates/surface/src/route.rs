//! Pointer and keyboard routing against the compositor's placements.

use crate::registry::SurfaceId;
use crate::wire::Rect;

/// Topmost surface containing `(x, y)`, using `z_order` bottom -> top.
pub fn surface_at(
    placements: &[(SurfaceId, Rect)],
    z_order: &[SurfaceId],
    x: i32,
    y: i32,
) -> Option<SurfaceId> {
    z_order.iter().rev().find_map(|id| {
        placements
            .iter()
            .find(|(surface, _)| surface == id)
            .filter(|(_, rect)| x >= rect.x && y >= rect.y && x < rect.right() && y < rect.bottom())
            .map(|(surface, _)| *surface)
    })
}

/// Keyboard target: the focused surface, if it still exists.
pub fn key_target(
    focused: Option<SurfaceId>,
    exists: impl Fn(SurfaceId) -> bool,
) -> Option<SurfaceId> {
    focused.filter(|id| exists(*id))
}
