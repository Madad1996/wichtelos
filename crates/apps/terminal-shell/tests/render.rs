use rkos_app_terminal::TerminalApp;
use rkos_de::app::{App, Rect};
use rkos_de::theme::Palette;
use rkos_surface_client::SurfaceBuffer;

#[test]
fn terminal_renders_into_a_shared_surface() {
    let mut app = TerminalApp::default();
    let mut memory = vec![0u8; 720 * 420 * 4];
    let mut surface = SurfaceBuffer::new(&mut memory, 720, 420, 720 * 4).expect("surface");
    let mut framebuffer = surface.framebuffer().expect("framebuffer");
    app.draw(
        &mut framebuffer,
        Rect::new(0, 0, 720, 420),
        &Palette::dark(),
    );
    let background = Palette::dark().window.to_rgb32();
    let painted = surface
        .pixels()
        .iter()
        .filter(|pixel| **pixel != background)
        .count();
    assert!(painted > 500, "terminal surface is blank: {painted}");
}
