//! Linux-style initial process stack (`argc`, `argv`, `envp`, `auxv`).
//!
//! A static musl program reads the auxiliary vector during startup, so even a
//! "hello world" needs more than an empty stack. The layout written here is
//! the standard AArch64 Linux one:
//!
//! ```text
//!   higher addresses
//!   +------------------+
//!   | string data      |
//!   | auxv (AT_NULL)   |
//!   | envp[] + NULL    |
//!   | argv[] + NULL    |
//!   | argc             |  <- SP at process entry (16-byte aligned)
//!   +------------------+
//!   lower addresses
//! ```

use alloc::vec::Vec;

use rkos_linux_abi::Errno;

use crate::elf::LoadedImage;
use crate::space::{MapFlags, UserSpace, PAGE_SIZE, STACK_SIZE, STACK_TOP};

/// Auxiliary vector keys (Linux `include/uapi/linux/auxvec.h`).
pub const AT_NULL: u64 = 0;
pub const AT_IGNORE: u64 = 1;
pub const AT_PHDR: u64 = 3;
pub const AT_PHENT: u64 = 4;
pub const AT_PHNUM: u64 = 5;
pub const AT_PAGESZ: u64 = 6;
pub const AT_BASE: u64 = 7;
pub const AT_ENTRY: u64 = 9;
pub const AT_UID: u64 = 11;
pub const AT_EUID: u64 = 12;
pub const AT_GID: u64 = 13;
pub const AT_EGID: u64 = 14;
pub const AT_HWCAP: u64 = 16;
pub const AT_CLKTCK: u64 = 17;
pub const AT_SECURE: u64 = 23;
pub const AT_RANDOM: u64 = 25;
pub const AT_HWCAP2: u64 = 26;
pub const AT_EXECFN: u64 = 31;

/// Maximum stack reservation accepted from a caller (64 MiB).
pub const MAX_STACK_SIZE: u64 = 64 * 1024 * 1024;

/// Build and map the initial stack for a new process.
///
/// Maps `stack_size` bytes ending at [`STACK_TOP`] and returns the initial
/// `SP_EL0` value. `image` supplies `AT_PHDR`/`AT_ENTRY`; pass `None` for a
/// hand-written SVC test binary that does not need them. `argv` should contain
/// at least the program name.
pub fn setup(
    space: &mut UserSpace,
    image: Option<&LoadedImage>,
    argv: &[&str],
    envp: &[&str],
    stack_size: u64,
) -> Result<u64, Errno> {
    let size = stack_size.max(PAGE_SIZE);
    if size > MAX_STACK_SIZE || size & (PAGE_SIZE - 1) != 0 {
        return Err(Errno::Inval);
    }
    let base = STACK_TOP.checked_sub(size).ok_or(Errno::Inval)?;
    space
        .map(base, size, MapFlags::USER_RW)
        .map_err(|error| error.errno())?;

    let mut cursor = STACK_TOP;
    let mut argv_ptrs: Vec<u64> = Vec::new();
    let mut envp_ptrs: Vec<u64> = Vec::new();
    argv_ptrs
        .try_reserve(argv.len())
        .map_err(|_| Errno::NoMem)?;
    envp_ptrs
        .try_reserve(envp.len())
        .map_err(|_| Errno::NoMem)?;

    for argument in argv {
        argv_ptrs.push(push_string(space, &mut cursor, argument)?);
    }
    for variable in envp {
        envp_ptrs.push(push_string(space, &mut cursor, variable)?);
    }
    let execfn = match argv.first() {
        Some(name) => *name,
        None => "",
    };
    let execfn_ptr = push_string(space, &mut cursor, execfn)?;

    // AT_RANDOM: 16 bytes for the C library stack canary. rkos has no RNG yet,
    // so use a fixed, non-secret pattern; replace once a CSPRNG exists.
    let random_ptr = align_down(cursor.saturating_sub(16), 16);
    if random_ptr < base {
        return Err(Errno::NoMem);
    }
    let random = [
        0x72, 0x6b, 0x6f, 0x73, 0x2d, 0x75, 0x73, 0x65, 0x72, 0x2d, 0x72, 0x6e, 0x64, 0x21, 0xa5,
        0x5a,
    ];
    space
        .write_bytes(random_ptr, &random)
        .map_err(|error| error.errno())?;
    cursor = random_ptr;

    // Auxiliary vector.
    let mut aux: Vec<(u64, u64)> = Vec::new();
    aux.try_reserve(16).map_err(|_| Errno::NoMem)?;
    if let Some(image) = image {
        if image.phdr != 0 {
            aux.push((AT_PHDR, image.phdr));
        }
        aux.push((AT_PHENT, image.phent as u64));
        aux.push((AT_PHNUM, image.phnum as u64));
        aux.push((AT_BASE, 0));
        aux.push((AT_ENTRY, image.entry));
    }
    aux.push((AT_PAGESZ, PAGE_SIZE));
    aux.push((AT_CLKTCK, 100));
    aux.push((AT_UID, 0));
    aux.push((AT_EUID, 0));
    aux.push((AT_GID, 0));
    aux.push((AT_EGID, 0));
    aux.push((AT_SECURE, 0));
    aux.push((AT_HWCAP, 0));
    aux.push((AT_HWCAP2, 0));
    aux.push((AT_RANDOM, random_ptr));
    aux.push((AT_EXECFN, execfn_ptr));
    aux.push((AT_NULL, 0));

    let words = 1 + argv_ptrs.len() + 1 + envp_ptrs.len() + 1 + aux.len() * 2;
    let bytes = words as u64 * 8;
    let sp = align_down(cursor.saturating_sub(bytes), 16);
    if sp < base + PAGE_SIZE {
        return Err(Errno::NoMem);
    }

    let mut at = sp;
    put_word(space, &mut at, argv_ptrs.len() as u64)?;
    for pointer in &argv_ptrs {
        put_word(space, &mut at, *pointer)?;
    }
    put_word(space, &mut at, 0)?; // argv terminator
    for pointer in &envp_ptrs {
        put_word(space, &mut at, *pointer)?;
    }
    put_word(space, &mut at, 0)?; // envp terminator
    for (key, value) in &aux {
        put_word(space, &mut at, *key)?;
        put_word(space, &mut at, *value)?;
    }
    Ok(sp)
}

fn put_word(space: &mut UserSpace, at: &mut u64, value: u64) -> Result<(), Errno> {
    space.write_u64(*at, value).map_err(|error| error.errno())?;
    *at += 8;
    Ok(())
}

fn push_string(space: &mut UserSpace, cursor: &mut u64, text: &str) -> Result<u64, Errno> {
    let bytes = text.as_bytes();
    let size = bytes.len() as u64 + 1;
    let start = cursor.checked_sub(size).ok_or(Errno::NoMem)?;
    space
        .write_bytes(start, bytes)
        .map_err(|error| error.errno())?;
    space
        .write_bytes(start + bytes.len() as u64, &[0])
        .map_err(|error| error.errno())?;
    *cursor = start;
    Ok(start)
}

const fn align_down(value: u64, align: u64) -> u64 {
    value & !(align - 1)
}

/// Default stack size (8 MiB), matching [`crate::space::STACK_SIZE`].
pub const DEFAULT_STACK_SIZE: u64 = STACK_SIZE;
