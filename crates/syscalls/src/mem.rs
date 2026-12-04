//! Memory syscalls: `brk`, `mmap`, `munmap`, `mprotect`, `mremap` and the
//! `madvise`/`msync`/`mlock` family.
//!
//! # Address model
//!
//! This crate does not own page tables; the user-mode runner and the MMU do.
//! It owns the *policy* (which addresses are handed out) so that the runner can
//! observe the result and map/unmap the corresponding pages:
//!
//! ```text
//! 0x4000_0000  HEAP_BASE        brk area, grows up to HEAP_END
//! 0x4400_0000  HEAP_END         (HEAP_BASE + 64 MiB)
//! 0x5000_0000  USER_MMAP_BASE   anonymous mmap bump area
//! 0x7F00_0000  USER_MMAP_END    (exclusive)
//! ```
//!
//! * `brk` returns the new break (or an error) and updates `ctx.brk`.
//! * `mmap` (without `MAP_FIXED`) returns `ctx.mmap_hint` and bumps it; with
//!   `MAP_FIXED` it returns the requested page-aligned address and advances
//!   the hint past it when necessary.
//! * `munmap`/`mprotect`/`mremap` validate the range against these two
//!   windows; everything outside is [`Errno::Fault`].
//!
//! `munmap` only shrinks the bump pointer when the unmapped range ends exactly
//! at the current hint (i.e. it is the topmost mapping); holes below the hint
//! are not reused. The page-table work is delegated to
//! [`rkos_linux_abi::UserMemory::map_anon`]/`map_phys`/`unmap` (runners that
//! map on demand answer `ENOSYS`, which this layer tolerates). File-backed
//! mappings (the framebuffer) are described by the VFS through
//! [`rkos_linux_abi::FileTable::mmap`] and may live anywhere in the runner's
//! user window below [`USER_SPACE_MAX`].
//!
//! `prot` arguments are accepted but not enforced here: the runner decides the
//! actual EL0 permission bits when it maps the page.

use rkos_linux_abi::{Errno, SyscallArgs, SyscallResult, UserMemory, UserPtr};

use crate::dispatch::SyscallCtx;

/// Smallest mapping unit.
pub const PAGE_SIZE: u64 = 4096;
/// Start of the `brk` heap.
pub const HEAP_BASE: u64 = 0x4000_0000;
/// Maximum heap size (`brk` may grow this far).
pub const HEAP_MAX: u64 = 64 * 1024 * 1024;
/// First address after the heap window.
pub const HEAP_END: u64 = HEAP_BASE + HEAP_MAX;
/// First address handed out by `mmap`.
pub const USER_MMAP_BASE: u64 = 0x5000_0000;
/// End (exclusive) of the anonymous mmap window.
pub const USER_MMAP_END: u64 = 0x0000_7F00_0000;

/// End (exclusive) of the user virtual address window (256 GiB, same as
/// `rkos_usermode::space::USER_MAX`). Device mappings (framebuffer) may live
/// above the classic anonymous window.
pub const USER_SPACE_MAX: u64 = 0x0000_0040_0000_0000;

// `prot`/`mmap` bits come from `rkos-linux-abi` so VFS, runner and syscalls
// cannot drift apart.
pub use rkos_linux_abi::mmap::{
    MAP_ANONYMOUS, MAP_FIXED, MAP_FIXED_NOREPLACE, MAP_PRIVATE, MAP_SHARED, PROT_EXEC, PROT_NONE,
    PROT_READ, PROT_WRITE,
};

// `mremap` flags.
/// The mapping may be moved to a new address.
pub const MREMAP_MAYMOVE: u64 = 1;
/// Move to the exact address given in `new_address`.
pub const MREMAP_FIXED: u64 = 2;

/// The program break, clamped to the heap window.
///
/// A caller that forgot to initialise `brk` (or that hands in garbage) is
/// treated as if the break were at [`HEAP_BASE`]; this keeps `brk`/`sysinfo`
/// well-defined without panicking.
pub(crate) fn current_brk(ctx: &SyscallCtx<'_>) -> u64 {
    let brk = *ctx.brk;
    if (HEAP_BASE..=HEAP_END).contains(&brk) {
        brk
    } else {
        HEAP_BASE
    }
}

/// Round `value` up to `PAGE_SIZE`, `None` on overflow.
fn page_up(value: u64) -> Option<u64> {
    value
        .checked_add(PAGE_SIZE - 1)
        .map(|v| v & !(PAGE_SIZE - 1))
}

/// Clamp/normalise the mmap bump pointer into the mapping window.
fn normalize_hint(hint: u64) -> u64 {
    match page_up(hint) {
        Some(h) if (USER_MMAP_BASE..=USER_MMAP_END).contains(&h) => h,
        _ => USER_MMAP_BASE,
    }
}

/// Normalise the bump pointer for device mappings such as `/dev/fb0`.
///
/// The runner decides where its user window is (`rkos_usermode` starts at
/// 128 GiB), so any page-aligned hint below [`USER_SPACE_MAX`] is accepted;
/// only a missing/garbage hint falls back to [`USER_MMAP_BASE`].
fn normalize_device_hint(hint: u64) -> u64 {
    match page_up(hint) {
        Some(h) if (PAGE_SIZE..USER_SPACE_MAX).contains(&h) => h,
        _ => USER_MMAP_BASE,
    }
}

/// Is `[addr, addr+len)` inside the anonymous mmap area handed out so far?
fn in_mmap_window(ctx: &SyscallCtx<'_>, addr: u64, len: u64) -> bool {
    if len == 0 || addr < USER_MMAP_BASE || addr & (PAGE_SIZE - 1) != 0 {
        return false;
    }
    let hint = normalize_hint(*ctx.mmap_hint);
    match addr.checked_add(len) {
        Some(end) => end <= hint && end <= USER_MMAP_END,
        None => false,
    }
}

/// Is `[addr, addr+len)` inside the heap (`HEAP_BASE..=brk`)?
fn in_heap_window(ctx: &SyscallCtx<'_>, addr: u64, len: u64) -> bool {
    if len == 0 || addr < HEAP_BASE {
        return false;
    }
    let brk = current_brk(ctx);
    match addr.checked_add(len) {
        Some(end) => end <= brk && end <= HEAP_END,
        None => false,
    }
}

/// Copy `len` bytes between two user ranges in 512-byte pieces.
///
/// Used by the moving `mremap`; never allocates.
fn copy_user_range(mem: &dyn UserMemory, dst: u64, src: u64, len: u64) -> Result<(), Errno> {
    let mut buf = [0u8; 512];
    let mut done: u64 = 0;
    while done < len {
        let n = (len - done).min(buf.len() as u64) as usize;
        let src_ptr = UserPtr(src.checked_add(done).ok_or(Errno::Fault)?);
        let dst_ptr = UserPtr(dst.checked_add(done).ok_or(Errno::Fault)?);
        mem.copy_from_user(src_ptr, &mut buf[..n])?;
        mem.copy_to_user(dst_ptr, &buf[..n])?;
        done += n as u64;
    }
    Ok(())
}

fn ranges_overlap(a_start: u64, a_end: u64, b_start: u64, b_end: u64) -> bool {
    a_start < b_end && b_start < a_end
}

/// `brk(addr)` / `brk(0)`.
///
/// * `addr == 0` returns the current break without changing it.
/// * `addr < HEAP_BASE` -> [`Errno::Fault`] (below the heap is not user
///   memory).
/// * `addr > HEAP_END` -> [`Errno::NoMem`] (heap limited to 64 MiB).
///
/// The break is byte-granular (no alignment requirement), like Linux.
pub fn brk(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let requested = args.a0;
    if requested == 0 {
        return Ok(current_brk(ctx));
    }
    if requested < HEAP_BASE {
        return Err(Errno::Fault);
    }
    if requested > HEAP_END {
        return Err(Errno::NoMem);
    }
    *ctx.brk = requested;
    Ok(requested)
}

/// `mmap(addr, len, prot, flags, fd, offset)`.
///
/// Supports both flavours the userland needs:
///
/// * **anonymous** (`MAP_ANONYMOUS`): zero-filled memory in the classic mmap
///   window ([`USER_MMAP_BASE`]..[`USER_MMAP_END`]); the kernel/runner may map
///   the pages itself (the layer additionally calls
///   [`rkos_linux_abi::UserMemory::map_anon`] and ignores `ENOSYS`),
/// * **device/file-backed** (e.g. `/dev/fb0` with `MAP_SHARED`): the physical
///   window comes from [`rkos_linux_abi::FileTable::mmap`] and is installed via
///   [`rkos_linux_abi::UserMemory::map_phys`]. The returned address is page
///   aligned and lies below [`USER_SPACE_MAX`].
///
/// Without `MAP_FIXED` the mapping starts at `ctx.mmap_hint` (bumped by the
/// page-rounded length); with `MAP_FIXED`/`MAP_FIXED_NOREPLACE` the requested
/// address is used after alignment/window checks (the hint moves past it when
/// necessary). `MAP_FIXED_NOREPLACE` is treated like `MAP_FIXED` because this
/// layer does not track individual mappings.
///
/// Errors: `len == 0` -> [`Errno::Inval`], bad alignment or a mapping larger
/// than the device window -> [`Errno::Inval`], out of address space ->
/// [`Errno::NoMem`], invalid fixed address / bad descriptor -> [`Errno::Fault`]
/// / [`Errno::BadF`], non-mappable file -> [`Errno::NotSupp`] (from the VFS).
///
/// `prot` is forwarded to the runner; the VFS decides whether the descriptor
/// was opened writable (the desktop opens `/dev/fb0` `O_RDWR`).
pub fn mmap(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let addr = args.a0;
    let len = args.a1;
    let prot = args.a2;
    let flags = args.a3;
    let fd = args.a4 as i32;
    let offset = args.a5;

    if len == 0 {
        return Err(Errno::Inval);
    }
    let map_len = page_up(len).ok_or(Errno::NoMem)?;
    let fixed = flags & (MAP_FIXED | MAP_FIXED_NOREPLACE) != 0;
    if fixed && addr & (PAGE_SIZE - 1) != 0 {
        return Err(Errno::Inval);
    }
    let anonymous = flags & MAP_ANONYMOUS != 0;

    let start = if anonymous {
        if fixed {
            if !(USER_MMAP_BASE..USER_MMAP_END).contains(&addr) {
                return Err(Errno::Fault);
            }
            addr
        } else {
            normalize_hint(*ctx.mmap_hint)
        }
    } else {
        if fixed {
            if !(PAGE_SIZE..USER_SPACE_MAX).contains(&addr) {
                return Err(Errno::Fault);
            }
            addr
        } else {
            normalize_device_hint(*ctx.mmap_hint)
        }
    };
    let end = start.checked_add(map_len).ok_or(Errno::NoMem)?;
    let limit = if anonymous {
        USER_MMAP_END
    } else {
        USER_SPACE_MAX
    };
    if end > limit {
        return Err(Errno::NoMem);
    }

    if anonymous {
        if let Err(err) = ctx.mem.map_anon(start, map_len, prot) {
            if err != Errno::NoSys {
                return Err(err);
            }
        }
    } else {
        if fd < 0 {
            return Err(Errno::BadF);
        }
        if offset & (PAGE_SIZE - 1) != 0 {
            return Err(Errno::Inval);
        }
        let info = ctx.files.mmap(fd, offset)?;
        // The device window must cover the whole mapping.
        if offset >= info.len || map_len > info.len - offset {
            return Err(Errno::Inval);
        }
        let phys = info.phys.checked_add(offset).ok_or(Errno::Inval)?;
        ctx.mem.map_phys(start, phys, map_len, prot)?;
    }

    if fixed {
        let hint = normalize_device_hint(*ctx.mmap_hint);
        if end > hint {
            *ctx.mmap_hint = end;
        }
    } else {
        *ctx.mmap_hint = end;
    }
    Ok(start)
}

/// `munmap(addr, len)`.
///
/// Validates alignment ([`Errno::Inval`]), the mapping window and that the
/// range was handed out ([`Errno::Fault`]), then tells the runner to remove
/// the pages ([`rkos_linux_abi::UserMemory::unmap`]; `ENOSYS` is fine for
/// bookkeeping-only runners). Unmapping the topmost mapping shrinks
/// `ctx.mmap_hint` back; holes below the top are not reused.
pub fn munmap(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let addr = args.a0;
    let len = args.a1;
    if addr & (PAGE_SIZE - 1) != 0 {
        return Err(Errno::Inval);
    }
    if len == 0 {
        return Err(Errno::Inval);
    }
    let map_len = page_up(len).ok_or(Errno::Inval)?;
    let end = addr.checked_add(map_len).ok_or(Errno::Inval)?;
    if !(USER_MMAP_BASE..USER_SPACE_MAX).contains(&addr) || end > USER_SPACE_MAX {
        return Err(Errno::Fault);
    }
    let hint = normalize_device_hint(*ctx.mmap_hint);
    if end > hint {
        // Never mapped (or already at/beyond the bump pointer).
        return Err(Errno::Fault);
    }
    match ctx.mem.unmap(addr, map_len) {
        Ok(()) | Err(Errno::NoSys) => {}
        Err(err) => return Err(err),
    }
    if end == hint {
        *ctx.mmap_hint = addr;
    }
    Ok(0)
}

/// `mprotect(addr, len, prot)`.
///
/// The range must be page aligned and lie in the heap (`HEAP_BASE..=brk`) or in
/// the mmap window; `prot` is recorded by the runner, not here. `len == 0`
/// succeeds (Linux semantics).
pub fn mprotect(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let addr = args.a0;
    let len = args.a1;
    if addr & (PAGE_SIZE - 1) != 0 {
        return Err(Errno::Inval);
    }
    if len == 0 {
        return Ok(0);
    }
    let prot_len = page_up(len).ok_or(Errno::Inval)?;
    if in_heap_window(ctx, addr, prot_len) || in_mmap_window(ctx, addr, prot_len) {
        Ok(0)
    } else {
        Err(Errno::Fault)
    }
}

/// `mremap(old_addr, old_size, new_size, flags[, new_addr])`.
///
/// Basic implementation:
///
/// * shrinking (`new_size <= old_size`) keeps the address,
/// * growing in place only works when the mapping ends at the bump pointer
///   (otherwise [`Errno::NoMem`] unless `MREMAP_MAYMOVE` is given),
/// * with `MREMAP_MAYMOVE` the mapping is moved to the bump pointer and the
///   bytes are copied through [`UserMemory`],
/// * with `MREMAP_FIXED` (which requires `MREMAP_MAYMOVE`) the mapping is
///   copied to `new_addr`; the ranges must not overlap.
///
/// The old pages are *not* freed here; the runner may unmap them once it sees
/// the new hint. That is a documented simplification.
pub fn mremap(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let old_addr = args.a0;
    let old_size = args.a1;
    let new_size = args.a2;
    let flags = args.a3;
    let new_addr = args.a4;

    if old_addr & (PAGE_SIZE - 1) != 0 {
        return Err(Errno::Inval);
    }
    if old_size == 0 || new_size == 0 {
        return Err(Errno::Inval);
    }
    if flags & !(MREMAP_MAYMOVE | MREMAP_FIXED) != 0 {
        return Err(Errno::Inval);
    }
    let may_move = flags & MREMAP_MAYMOVE != 0;
    let fixed = flags & MREMAP_FIXED != 0;
    if fixed && !may_move {
        return Err(Errno::Inval);
    }

    let old_len = page_up(old_size).ok_or(Errno::Inval)?;
    let new_len = page_up(new_size).ok_or(Errno::NoMem)?;
    let old_end = old_addr.checked_add(old_len).ok_or(Errno::Inval)?;
    let hint = normalize_hint(*ctx.mmap_hint);
    if old_addr < USER_MMAP_BASE || old_end > hint || old_end > USER_MMAP_END {
        return Err(Errno::Fault);
    }

    let copy_len = old_size.min(new_size);
    let destination = if fixed {
        if new_addr & (PAGE_SIZE - 1) != 0 {
            return Err(Errno::Inval);
        }
        if !(USER_MMAP_BASE..USER_MMAP_END).contains(&new_addr) {
            return Err(Errno::Fault);
        }
        let new_end = new_addr.checked_add(new_len).ok_or(Errno::NoMem)?;
        if new_end > USER_MMAP_END {
            return Err(Errno::NoMem);
        }
        if ranges_overlap(old_addr, old_end, new_addr, new_end) {
            return Err(Errno::Inval);
        }
        *ctx.mmap_hint = hint.max(new_end);
        Some(new_addr)
    } else if new_len <= old_len {
        // Shrink/grow within the rounded size: stays where it is.
        None
    } else if may_move {
        let start = hint;
        let end = start.checked_add(new_len).ok_or(Errno::NoMem)?;
        if end > USER_MMAP_END {
            return Err(Errno::NoMem);
        }
        *ctx.mmap_hint = end;
        Some(start)
    } else {
        // In-place growth is only safe at the top of the bump area.
        if old_end != hint {
            return Err(Errno::NoMem);
        }
        let end = old_addr.checked_add(new_len).ok_or(Errno::NoMem)?;
        if end > USER_MMAP_END {
            return Err(Errno::NoMem);
        }
        *ctx.mmap_hint = end;
        None
    };

    match destination {
        Some(dst) => {
            if dst != old_addr {
                copy_user_range(&*ctx.mem, dst, old_addr, copy_len)?;
            }
            Ok(dst)
        }
        None => Ok(old_addr),
    }
}

/// `madvise(addr, len, advice)` - accepted and ignored.
pub fn madvise(_ctx: &mut SyscallCtx<'_>, _args: &SyscallArgs) -> SyscallResult {
    Ok(0)
}

/// `msync(addr, len, flags)` - accepted and ignored (memory is coherent).
pub fn msync(_ctx: &mut SyscallCtx<'_>, _args: &SyscallArgs) -> SyscallResult {
    Ok(0)
}

/// `mlock(addr, len)` - accepted and ignored (everything is resident).
pub fn mlock(_ctx: &mut SyscallCtx<'_>, _args: &SyscallArgs) -> SyscallResult {
    Ok(0)
}

/// `munlock(addr, len)` - accepted and ignored.
pub fn munlock(_ctx: &mut SyscallCtx<'_>, _args: &SyscallArgs) -> SyscallResult {
    Ok(0)
}

/// `mlockall(flags)` - accepted and ignored.
pub fn mlockall(_ctx: &mut SyscallCtx<'_>, _args: &SyscallArgs) -> SyscallResult {
    Ok(0)
}

/// `munlockall()` - accepted and ignored.
pub fn munlockall(_ctx: &mut SyscallCtx<'_>, _args: &SyscallArgs) -> SyscallResult {
    Ok(0)
}
