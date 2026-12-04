//! Host tests for the user address space, permissions and `UserMemory`.

use rkos_linux_abi::{Errno, UserMemory, UserPtr};
use rkos_usermode::space::{MapError, MapFlags, UserSpace, HEAP_BASE, HEAP_LIMIT, PAGE_SIZE};
use rkos_usermode::stack;

#[test]
fn map_translate_write_unmap() {
    let mut space = UserSpace::new().unwrap();
    space
        .map(0x10_0000, 2 * PAGE_SIZE, MapFlags::USER_RW)
        .unwrap();
    let pa = space.translate(0x10_0000).unwrap();
    assert_eq!(pa & (PAGE_SIZE - 1), 0);
    space.write_bytes(0x10_0000, b"hello").unwrap();
    let mut buffer = [0u8; 5];
    space.read_bytes(0x10_0000, &mut buffer).unwrap();
    assert_eq!(&buffer, b"hello");
    assert!(space.unmap(0x10_0000, 2 * PAGE_SIZE).is_ok());
    assert_eq!(space.translate(0x10_0000), None);
    assert_eq!(space.unmap(0x10_0000, PAGE_SIZE), Err(MapError::NotMapped));
}

#[test]
fn rejects_misaligned_and_out_of_range() {
    let mut space = UserSpace::new().unwrap();
    assert_eq!(
        space.map(0x10_0001, PAGE_SIZE, MapFlags::USER_RW),
        Err(MapError::Alignment)
    );
    assert_eq!(
        space.map(0x0, PAGE_SIZE, MapFlags::USER_RW),
        Err(MapError::OutOfRange)
    );
    assert_eq!(
        space.map(0x40_0000_0000, PAGE_SIZE, MapFlags::USER_RW),
        Err(MapError::OutOfRange)
    );
    assert_eq!(space.map(0x10_0000, PAGE_SIZE, MapFlags::USER_RW), Ok(()));
    assert_eq!(
        space.map(0x10_0000, PAGE_SIZE, MapFlags::USER_RX),
        Err(MapError::AlreadyMapped)
    );
}

#[test]
fn map_rollback_keeps_previous_pages() {
    let mut space = UserSpace::new().unwrap();
    space.map(0x10_0000, PAGE_SIZE, MapFlags::USER_RW).unwrap();
    // The first page is already mapped; the second one must be rolled back.
    assert_eq!(
        space.map(0x10_0000, 2 * PAGE_SIZE, MapFlags::USER_RW),
        Err(MapError::AlreadyMapped)
    );
    assert!(space.translate(0x10_0000).is_some());
    assert!(space.translate(0x10_1000).is_none());
    assert_eq!(space.map(0x10_1000, PAGE_SIZE, MapFlags::USER_RW), Ok(()));
}

#[test]
fn user_memory_roundtrip_and_permissions() {
    let mut space = UserSpace::new().unwrap();
    space.map(0x20_0000, PAGE_SIZE, MapFlags::USER_RW).unwrap();
    space.map(0x30_0000, PAGE_SIZE, MapFlags::USER_RO).unwrap();

    space
        .copy_to_user(UserPtr::new(0x20_0000), b"hello world")
        .unwrap();
    let mut buffer = [0u8; 11];
    space
        .copy_from_user(UserPtr::new(0x20_0000), &mut buffer)
        .unwrap();
    assert_eq!(&buffer, b"hello world");

    assert!(space.validate_write(UserPtr::new(0x20_0000), 11).is_ok());
    assert_eq!(
        space.copy_to_user(UserPtr::new(0x30_0000), b"x"),
        Err(Errno::Fault)
    );
    assert_eq!(
        space.validate_write(UserPtr::new(0x30_0000), 1),
        Err(Errno::Fault)
    );
    assert_eq!(
        space.copy_from_user(UserPtr::new(0x99_0000), &mut buffer),
        Err(Errno::Fault)
    );
    assert_eq!(
        space.validate_read(UserPtr::new(0x40_0000_0000 - 1), 2),
        Err(Errno::Fault)
    );
}

#[test]
fn copy_string_from_user() {
    let mut space = UserSpace::new().unwrap();
    space.map(0x40_0000, PAGE_SIZE, MapFlags::USER_RW).unwrap();
    space.write_bytes(0x40_0000, b"rkos\0rest").unwrap();
    let text = space
        .copy_string_from_user(UserPtr::new(0x40_0000), 16)
        .unwrap();
    assert_eq!(text, "rkos");
    // No NUL within `max` -> EINVAL.
    assert_eq!(
        space.copy_string_from_user(UserPtr::new(0x40_0000), 4),
        Err(Errno::Inval)
    );
}

#[test]
fn brk_grows_and_shrinks_inside_window() {
    let mut space = UserSpace::new().unwrap();
    assert_eq!(space.brk_current(), HEAP_BASE);
    assert_eq!(space.brk(HEAP_BASE + 0x2000), HEAP_BASE + 0x2000);
    space.write_bytes(HEAP_BASE, b"heap").unwrap();
    let mut buffer = [0u8; 4];
    space.read_bytes(HEAP_BASE, &mut buffer).unwrap();
    assert_eq!(&buffer, b"heap");
    assert_eq!(space.brk(HEAP_LIMIT + PAGE_SIZE), HEAP_BASE + 0x2000);
    assert_eq!(space.brk(HEAP_BASE), HEAP_BASE);
    assert_eq!(space.translate(HEAP_BASE), None);
}

#[test]
fn initial_stack_has_argc_argv_and_auxv() {
    let mut space = UserSpace::new().unwrap();
    let sp = stack::setup(
        &mut space,
        None,
        &["hello", "--flag"],
        &["PATH=/bin"],
        0x1_0000,
    )
    .unwrap();
    assert_eq!(sp & 0xf, 0);
    assert_eq!(space.read_u64(sp).unwrap(), 2); // argc
    let argv0 = space.read_u64(sp + 8).unwrap();
    let argv1 = space.read_u64(sp + 16).unwrap();
    let mut bytes = [0u8; 6];
    space.read_bytes(argv0, &mut bytes[..5]).unwrap();
    assert_eq!(&bytes[..5], b"hello");
    space.read_bytes(argv1, &mut bytes).unwrap();
    assert_eq!(&bytes, b"--flag");
    let argv3 = space.read_u64(sp + 24).unwrap();
    assert_eq!(argv3, 0); // argv terminator
                          // AT_PAGESZ is present somewhere after the envp terminator.
    let mut cursor = sp + 32;
    let mut found_pagesz = false;
    for _ in 0..32 {
        let key = space.read_u64(cursor).unwrap();
        let value = space.read_u64(cursor + 8).unwrap();
        if key == 0 {
            break;
        }
        if key == 6 {
            assert_eq!(value, PAGE_SIZE);
            found_pagesz = true;
        }
        cursor += 16;
    }
    assert!(found_pagesz);
}
