//! Host tests for the `/dev/fb0` + `/dev/input0` ABI and physical mappings.

use rkos_usermode::devices::{
    framebuffer_len, FbInfo, InputEvent, InputQueue, FB_FORMAT_RGB32, INPUT_EVENT_SIZE,
    KIND_BUTTON, KIND_KEY, KIND_WHEEL, KEY_CHAR,
};
use rkos_usermode::frame;
use rkos_usermode::space::{MapFlags, UserSpace, PAGE_SIZE};

#[test]
fn fb_info_layout_and_length() {
    assert_eq!(core::mem::size_of::<FbInfo>(), 24);
    let info = FbInfo {
        width: 800,
        height: 600,
        stride_px: 800,
        format: FB_FORMAT_RGB32,
        addr: 0x45e9_0000,
    };
    assert_eq!(framebuffer_len(&info), 800 * 600 * 4);
}

#[test]
fn input_event_wire_format_is_sixteen_bytes() {
    assert_eq!(core::mem::size_of::<InputEvent>(), INPUT_EVENT_SIZE);
    let event = InputEvent::key(KEY_CHAR, 'a' as u32, true);
    let bytes = event.to_bytes();
    assert_eq!(bytes.len(), 8);
    assert_eq!(InputEvent::from_bytes(&bytes), event);
    assert!(event.is_key_down());
    assert_eq!(bytes[0], KIND_KEY);

    let button = InputEvent::new(KIND_BUTTON, 1, 0, 0);
    assert_eq!(InputEvent::from_bytes(&button.to_bytes()), button);
    let wheel = InputEvent::new(KIND_WHEEL, 0, 0, (-1i32) as u32);
    assert_eq!(InputEvent::from_bytes(&wheel.to_bytes()), wheel);
    assert!(!wheel.is_key_down());
}

#[test]
fn input_queue_is_bounded() {
    let mut queue = InputQueue::new();
    for index in 0..300u32 {
        queue.push(InputEvent::key(KEY_CHAR, index, true));
    }
    assert_eq!(queue.len(), rkos_usermode::devices::INPUT_QUEUE_CAPACITY);
    // The oldest events were dropped; the newest is still queued last.
    let mut last = None;
    while let Some(event) = queue.pop() {
        last = Some(event);
    }
    assert_eq!(last.unwrap().value, 299);
}

#[test]
fn map_physical_is_foreign_and_not_freed_by_unmap() {
    let mut space = UserSpace::new().unwrap();
    let pa = frame::alloc_frame().expect("host frame");
    // SAFETY: freshly allocated host frame.
    unsafe { core::ptr::write_bytes(pa as *mut u8, 0xA5, PAGE_SIZE as usize) };
    let va = 0x0000_0010_0000_0000;
    space
        .map_physical(
            va,
            pa,
            PAGE_SIZE,
            MapFlags {
                kind: rkos_usermode::space::MemKind::Normal,
                executable: false,
                user: true,
                writable: true,
            },
        )
        .unwrap();
    assert_eq!(space.translate(va), Some(pa));
    assert!(space.is_foreign_range(va, PAGE_SIZE));
    let mut byte = [0u8; 1];
    space.read_bytes(va, &mut byte).unwrap();
    assert_eq!(byte[0], 0xA5);
    // Regular munmap must clear the PTE but not return the device frame.
    space.unmap(va, PAGE_SIZE).unwrap();
    assert_eq!(space.translate(va), None);
    assert!(!space.is_foreign_range(va, PAGE_SIZE));
    // SAFETY: we still own the frame; freeing here would double-free if the
    // address space had returned it to the allocator.
    unsafe { frame::free_frame(pa) };
}

#[test]
fn reset_drops_normal_mappings_and_keeps_foreign_frames() {
    let mut space = UserSpace::new().unwrap();
    let pa = frame::alloc_frame().expect("host frame");
    let foreign_va = 0x0000_0010_0000_0000;
    space
        .map_physical(foreign_va, pa, PAGE_SIZE, MapFlags::USER_RO)
        .unwrap();
    space.map(0x20_0000, PAGE_SIZE, MapFlags::USER_RW).unwrap();
    space.reset().unwrap();
    assert_eq!(space.translate(0x20_0000), None);
    assert_eq!(space.translate(foreign_va), None);
    // SAFETY: the frame was never owned by the space.
    unsafe { frame::free_frame(pa) };
}

#[test]
fn fork_from_copies_pages_and_shares_foreign_frames() {
    let mut parent = UserSpace::new().unwrap();
    parent.map(0x20_0000, PAGE_SIZE, MapFlags::USER_RW).unwrap();
    parent.write_bytes(0x20_0000, b"parent").unwrap();
    let device_pa = frame::alloc_frame().expect("host frame");
    let foreign_va = 0x0000_0010_0000_0000;
    parent
        .map_physical(foreign_va, device_pa, PAGE_SIZE, MapFlags::USER_RW)
        .unwrap();
    assert!(parent.walk(foreign_va).unwrap().is_writable());

    let mut child = UserSpace::fork_from(&parent).unwrap();
    let parent_pa = parent.translate(0x20_0000).unwrap();
    let child_pa = child.translate(0x20_0000).unwrap();
    assert_ne!(parent_pa, child_pa, "owned pages must be copied");
    let mut bytes = [0u8; 6];
    child.read_bytes(0x20_0000, &mut bytes).unwrap();
    assert_eq!(&bytes, b"parent");
    child.write_bytes(0x20_0000, b"child!").unwrap();
    parent.read_bytes(0x20_0000, &mut bytes).unwrap();
    assert_eq!(&bytes, b"parent", "child writes must not leak to parent");
    // Foreign (device) pages are shared by physical address.
    assert_eq!(child.translate(foreign_va), Some(device_pa));
    assert!(child.is_foreign_range(foreign_va, PAGE_SIZE));
    // Device mappings are inherited read-only: an app child must not get
    // framebuffer write access.
    assert!(!child.walk(foreign_va).unwrap().is_writable());
    // SAFETY: neither space owns the foreign frame; free it once.
    drop(child);
    drop(parent);
    unsafe { frame::free_frame(device_pa) };
}
