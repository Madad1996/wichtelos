//! Host tests for the ELF64 loader: headers, segments, BSS and relocations.

mod common;

use common::{build, dynamic, rela, Seg, ET_DYN, ET_EXEC, PF_R, PF_W, PF_X, PT_INTERP};
use rkos_linux_abi::Errno;
use rkos_usermode::elf::{load, load_at};
use rkos_usermode::space::UserSpace;

fn code_segment(flags: u32, vaddr: u64, filesz: u64, memsz: u64) -> Seg {
    Seg::load(flags, 0x200, vaddr, filesz, memsz)
}

#[test]
fn loads_et_exec_with_bss_and_entry() {
    let image = build(
        ET_EXEC,
        0x40_0000,
        &[code_segment(PF_R | PF_X, 0x40_0000, 4, 0x1024)],
        &[(0x200, &[0x1f, 0x20, 0x03, 0xd5])],
    );
    let mut space = UserSpace::new().unwrap();
    let loaded = load(&mut space, &image).unwrap();
    assert_eq!(loaded.entry, 0x40_0000);
    assert_eq!(loaded.bias, 0);
    assert_eq!(loaded.load_min, 0x40_0000);
    assert_eq!(loaded.load_max, 0x40_2000);
    let mut bytes = [0u8; 4];
    space.read_bytes(0x40_0000, &mut bytes).unwrap();
    assert_eq!(bytes, [0x1f, 0x20, 0x03, 0xd5]);
    // BSS is zeroed in the second page.
    let mut bss = [0xffu8; 16];
    space.read_bytes(0x40_1000, &mut bss).unwrap();
    assert_eq!(bss, [0u8; 16]);
    assert!(space.walk(loaded.entry).unwrap().is_executable());
}

#[test]
fn loads_static_pie_and_applies_relative_relocation() {
    let reloc = rela(0x200, 1027, 0x1234);
    let dyn_entries = dynamic(&[(7, 0x300), (8, 24), (9, 24), (0, 0)]);
    let mut payload = vec![0u8; 0x400];
    payload[0x200..0x208].copy_from_slice(&0u64.to_le_bytes());
    payload[0x280..0x280 + dyn_entries.len()].copy_from_slice(&dyn_entries);
    payload[0x300..0x318].copy_from_slice(&reloc);
    let image = build(
        ET_DYN,
        0x100,
        &[
            Seg::load(PF_R | PF_W | PF_X, 0, 0, 0x400, 0x400),
            Seg {
                p_type: common::PT_DYNAMIC,
                flags: PF_R | PF_W,
                offset: 0x280,
                vaddr: 0x280,
                filesz: dyn_entries.len() as u64,
                memsz: dyn_entries.len() as u64,
            },
        ],
        &[(0, &payload)],
    );
    let mut space = UserSpace::new().unwrap();
    let loaded = load_at(&mut space, &image, Some(0x40_0000)).unwrap();
    assert_eq!(loaded.bias, 0x40_0000);
    assert_eq!(loaded.entry, 0x40_0100);
    assert_eq!(loaded.e_type, ET_DYN);
    assert_eq!(
        space.read_u64(0x40_0000 + 0x200).unwrap(),
        0x40_0000 + 0x1234
    );
}

#[test]
fn rejects_unsupported_relocation_type() {
    let reloc = rela(0x200, 257, 7); // R_AARCH64_ABS64
    let dyn_entries = dynamic(&[(7, 0x300), (8, 24), (9, 24), (0, 0)]);
    let mut payload = vec![0u8; 0x400];
    payload[0x280..0x280 + dyn_entries.len()].copy_from_slice(&dyn_entries);
    payload[0x300..0x318].copy_from_slice(&reloc);
    let image = build(
        ET_DYN,
        0x100,
        &[
            Seg::load(PF_R | PF_W | PF_X, 0, 0, 0x400, 0x400),
            Seg {
                p_type: common::PT_DYNAMIC,
                flags: PF_R | PF_W,
                offset: 0x280,
                vaddr: 0x280,
                filesz: dyn_entries.len() as u64,
                memsz: dyn_entries.len() as u64,
            },
        ],
        &[(0, &payload)],
    );
    let mut space = UserSpace::new().unwrap();
    assert_eq!(
        load_at(&mut space, &image, Some(0x40_0000)),
        Err(Errno::NoExec)
    );
}

#[test]
fn accepts_none_relocation() {
    let reloc = rela(0x200, 0, 0);
    let dyn_entries = dynamic(&[(7, 0x300), (8, 24), (9, 24), (0, 0)]);
    let mut payload = vec![0u8; 0x400];
    payload[0x280..0x280 + dyn_entries.len()].copy_from_slice(&dyn_entries);
    payload[0x300..0x318].copy_from_slice(&reloc);
    let image = build(
        ET_DYN,
        0x100,
        &[
            Seg::load(PF_R | PF_W | PF_X, 0, 0, 0x400, 0x400),
            Seg {
                p_type: common::PT_DYNAMIC,
                flags: PF_R | PF_W,
                offset: 0x280,
                vaddr: 0x280,
                filesz: dyn_entries.len() as u64,
                memsz: dyn_entries.len() as u64,
            },
        ],
        &[(0, &payload)],
    );
    let mut space = UserSpace::new().unwrap();
    assert!(load_at(&mut space, &image, Some(0x40_0000)).is_ok());
}

#[test]
fn rejects_interpreter() {
    let image = build(
        ET_EXEC,
        0x40_0000,
        &[
            code_segment(PF_R | PF_X, 0x40_0000, 4, 4),
            Seg {
                p_type: PT_INTERP,
                flags: PF_R,
                offset: 0x200,
                vaddr: 0,
                filesz: 4,
                memsz: 4,
            },
        ],
        &[(0x200, b"/lib")],
    );
    let mut space = UserSpace::new().unwrap();
    assert_eq!(load(&mut space, &image), Err(Errno::NoExec));
}

#[test]
fn rejects_entry_in_non_executable_segment() {
    let image = build(
        ET_EXEC,
        0x40_0000,
        &[code_segment(PF_R | PF_W, 0x40_0000, 4, 4)],
        &[(0x200, &[0u8; 4])],
    );
    let mut space = UserSpace::new().unwrap();
    assert_eq!(load(&mut space, &image), Err(Errno::NoExec));
}

#[test]
fn rejects_malformed_images_without_panicking() {
    let mut space = UserSpace::new().unwrap();
    assert_eq!(load(&mut space, &[]), Err(Errno::NoExec));
    assert_eq!(load(&mut space, b"not an elf at all"), Err(Errno::NoExec));
    let mut bad = build(
        ET_EXEC,
        0x40_0000,
        &[code_segment(PF_R | PF_X, 0x40_0000, 4, 4)],
        &[(0x200, &[0u8; 4])],
    );
    bad[0] = 0;
    assert_eq!(load(&mut space, &bad), Err(Errno::NoExec));

    let mut wrong_machine = build(
        ET_EXEC,
        0x40_0000,
        &[code_segment(PF_R | PF_X, 0x40_0000, 4, 4)],
        &[(0x200, &[0u8; 4])],
    );
    wrong_machine[18] = 0x3e; // x86-64 EM_X86_64
    assert_eq!(load(&mut space, &wrong_machine), Err(Errno::NoExec));

    let mut short_phdr = build(
        ET_EXEC,
        0x40_0000,
        &[code_segment(PF_R | PF_X, 0x40_0000, 4, 4)],
        &[(0x200, &[0u8; 4])],
    );
    // e_phoff = 0x1000 (outside the file).
    short_phdr[32..40].copy_from_slice(&0x1000u64.to_le_bytes());
    assert_eq!(load(&mut space, &short_phdr), Err(Errno::NoExec));

    let mut bad_sizes = build(
        ET_EXEC,
        0x40_0000,
        &[code_segment(PF_R | PF_X, 0x40_0000, 4, 4)],
        &[(0x200, &[0u8; 4])],
    );
    // p_filesz (offset 64 + 32) > p_memsz (offset 64 + 40).
    bad_sizes[96..104].copy_from_slice(&8u64.to_le_bytes());
    bad_sizes[104..112].copy_from_slice(&4u64.to_le_bytes());
    assert_eq!(load(&mut space, &bad_sizes), Err(Errno::NoExec));

    let mut huge = build(
        ET_EXEC,
        0x40_0000,
        &[code_segment(PF_R | PF_X, 0x40_0000, 4, 4)],
        &[(0x200, &[0u8; 4])],
    );
    huge[104..112].copy_from_slice(&(256u64 * 1024 * 1024).to_le_bytes()); // p_memsz
    assert!(load(&mut space, &huge).is_err());
}

#[test]
fn rejects_et_exec_outside_user_window() {
    let image = build(
        ET_EXEC,
        0x40_0000,
        &[Seg::load(PF_R | PF_X, 0x200, 0, 4, 4)],
        &[(0x200, &[0u8; 4])],
    );
    let mut space = UserSpace::new().unwrap();
    assert_eq!(load(&mut space, &image), Err(Errno::NoExec));
}
