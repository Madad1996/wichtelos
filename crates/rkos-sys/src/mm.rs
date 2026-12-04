//! Memory syscalls (`mmap`, `munmap`, `mprotect`, `brk`).

use crate::abi::{MAP_ANONYMOUS, MAP_PRIVATE, PROT_READ, PROT_WRITE};
use crate::errno::{Errno, Result};
use crate::nr;
use crate::syscall;

/// `mmap(2)`: map `len` bytes and return the base address.
pub fn mmap(addr: usize, len: usize, prot: u32, flags: u32, fd: i32, offset: u64) -> Result<*mut u8> {
    // SAFETY: the kernel validates the address range; `fd` is only used for
    // file-backed mappings (the caller guarantees it is open then).
    let ret = unsafe {
        syscall::syscall6(
            nr::MMAP,
            addr,
            len,
            prot as usize,
            flags as usize,
            fd as i64 as usize,
            offset as usize,
        )
    };
    let addr = syscall::cvt(ret)?;
    if addr == crate::abi::MAP_FAILED {
        Err(Errno::ENOMEM)
    } else {
        Ok(addr as *mut u8)
    }
}

/// Anonymous private read/write mapping.
pub fn mmap_anon(len: usize) -> Result<*mut u8> {
    mmap(0, len, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0)
}

/// `munmap(2)`.
pub fn munmap(addr: usize, len: usize) -> Result<()> {
    // SAFETY: plain address/length arguments.
    let ret = unsafe { syscall::syscall2(nr::MUNMAP, addr, len) };
    syscall::cvt_unit(ret)
}

/// `mprotect(2)`.
pub fn mprotect(addr: usize, len: usize, prot: u32) -> Result<()> {
    // SAFETY: plain arguments.
    let ret = unsafe { syscall::syscall3(nr::MPROTECT, addr, len, prot as usize) };
    syscall::cvt_unit(ret)
}

/// `mremap(2)` (raw; flags are kernel-specific).
pub fn mremap(old_addr: usize, old_size: usize, new_size: usize, flags: u32) -> Result<*mut u8> {
    // SAFETY: plain arguments.
    let ret = unsafe {
        syscall::syscall4(
            nr::MREMAP,
            old_addr,
            old_size,
            new_size,
            flags as usize,
        )
    };
    syscall::cvt(ret).map(|addr| addr as *mut u8)
}

/// `brk(2)`: set the program break and return the new (or unchanged) break.
pub fn brk(addr: usize) -> usize {
    // SAFETY: plain address argument.
    unsafe { syscall::syscall1(nr::BRK, addr) as usize }
}

/// `madvise(2)`.
pub fn madvise(addr: usize, len: usize, advice: i32) -> Result<()> {
    // SAFETY: plain arguments.
    let ret = unsafe {
        syscall::syscall3(nr::MADVISE, addr, len, advice as i64 as usize)
    };
    syscall::cvt_unit(ret)
}
