//! Allocation audit for the presentation path.
//!
//! The DE process runs on a bump allocator that never frees. A `Vec`/`Box`
//! created per frame therefore drains the heap until `alloc` fails (the
//! observed `memory allocation of 4096 bytes failed`). `Desktop::render_present`
//! must be allocation-free after the lazy compositor exists; this test counts
//! every call to the global allocator around a series of cursor-only presents.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use rkos_de::Desktop;
use rkos_gfx::{Framebuffer, PixelFormat};

struct CountingAllocator;

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::SeqCst);
        // SAFETY: delegated to the system allocator with the same layout.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::SeqCst);
        // SAFETY: delegated to the system allocator with the same layout.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the pointer/layout came from the system allocator above.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::SeqCst);
        // SAFETY: delegated to the system allocator with the same arguments.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

#[test]
fn render_present_is_allocation_free_after_warmup() {
    const WIDTH: usize = 320;
    const HEIGHT: usize = 200;

    let mut desktop = Desktop::new();
    desktop.set_screen_size(WIDTH as i32, HEIGHT as i32);
    // A wallpaper is cached as a screen-sized RGB32 buffer; presenting frames
    // with it must not allocate either (no decode/scale per frame).
    assert!(desktop.set_wallpaper_rgba(
        vec![0x40; WIDTH * HEIGHT * 4],
        WIDTH as u32,
        HEIGHT as u32
    ));

    let mut bytes = vec![0u8; WIDTH * HEIGHT * 4];
    let ptr = bytes.as_mut_ptr();
    // SAFETY: the vector owns the backing store and outlives the view.
    let mut fb = unsafe { Framebuffer::new_ram(ptr, WIDTH, HEIGHT, WIDTH, PixelFormat::Rgb32) }
        .expect("valid framebuffer geometry");

    // Warm-up: creates the lazy compositor and logs the first full frame.
    let full = desktop.render_present(&mut fb, true);
    assert_eq!(full as usize, WIDTH * HEIGHT * 4);

    let before = ALLOCATIONS.load(Ordering::SeqCst);
    for step in 0..20 {
        assert!(desktop.set_cursor(20 + step, 30 + step));
        let copied = desktop.render_present(&mut fb, true);
        assert!(
            (copied as usize) < WIDTH * HEIGHT * 4 / 10,
            "cursor present copied too much: {copied} bytes"
        );
    }
    let after = ALLOCATIONS.load(Ordering::SeqCst);

    assert_eq!(
        after - before,
        0,
        "render_present allocated {} times in 20 cursor frames",
        after - before
    );

    // Same audit with the FPS/profiler overlay visible: the panel background,
    // sparkline, text lines and client rows are all drawn from stack buffers /
    // fixed arrays, so the render path must stay allocation-free.
    assert!(desktop.toggle_perf_overlay(), "overlay becomes visible");
    let before_overlay = ALLOCATIONS.load(Ordering::SeqCst);
    for step in 0..20u64 {
        assert!(desktop.set_cursor(20 + step as i32, 30 + step as i32));
        desktop.perf_note_frame(step * 16, step * 16 + 2, 1234);
        let copied = desktop.render_present(&mut fb, true);
        assert!(
            (copied as usize) <= WIDTH * HEIGHT * 4,
            "overlay present copied more than a full frame: {copied} bytes"
        );
    }
    let after_overlay = ALLOCATIONS.load(Ordering::SeqCst);
    assert_eq!(
        after_overlay - before_overlay,
        0,
        "render_present with a visible overlay allocated {} times in 20 frames",
        after_overlay - before_overlay
    );
}
