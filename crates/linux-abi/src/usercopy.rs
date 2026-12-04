//! Validated access to user memory.
//!
//! Syscalls never dereference user pointers directly: they go through a
//! [`UserMemory`] implementation that validates the range against the process'
//! page tables and translates it. That keeps the syscall table portable and
//! host-testable with a mock implementation.
use crate::abi::Errno;

/// A pointer supplied by a user process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserPtr(pub u64);

impl UserPtr {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn is_null(&self) -> bool {
        self.0 == 0
    }

    pub fn checked_add(&self, len: u64) -> Option<UserPtr> {
        self.0.checked_add(len).map(UserPtr)
    }
}

/// A user pointer plus a length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserSlice {
    pub ptr: UserPtr,
    pub len: u64,
}

impl UserSlice {
    pub const fn new(ptr: UserPtr, len: u64) -> Self {
        Self { ptr, len }
    }

    pub fn end(&self) -> Option<u64> {
        self.ptr.0.checked_add(self.len)
    }
}

/// Access to the currently running process' memory.
///
/// Implemented by the user-mode runner (page-table aware); mocked in tests.
pub trait UserMemory {
    /// Copy `dst.len()` bytes from user memory into `dst`.
    fn copy_from_user(&self, src: UserPtr, dst: &mut [u8]) -> Result<(), Errno>;

    /// Copy `src` into user memory.
    fn copy_to_user(&self, dst: UserPtr, src: &[u8]) -> Result<(), Errno>;

    /// Read a NUL-terminated UTF-8/ASCII string, at most `max` bytes.
    fn copy_string_from_user(&self, src: UserPtr, max: usize) -> Result<&str, Errno>;

    /// `true` when the whole range is mapped and readable.
    fn validate_read(&self, start: UserPtr, len: u64) -> Result<(), Errno>;

    /// `true` when the whole range is mapped and writable.
    fn validate_write(&self, start: UserPtr, len: u64) -> Result<(), Errno>;

    /// Establish an anonymous, zero-filled mapping at `va`.
    ///
    /// `prot` uses the [`crate::mmap`] `PROT_*` bits. The syscall layer calls
    /// this for `mmap(MAP_ANONYMOUS)`; a runner that maps pages lazily (or
    /// that is bypassed by the kernel's own memory handler) returns
    /// [`Errno::NoSys`], which the syscall layer treats as "bookkeeping only".
    fn map_anon(&mut self, _va: u64, _len: u64, _prot: u64) -> Result<(), Errno> {
        Err(Errno::NoSys)
    }

    /// Map `len` bytes of physical memory (a device window) at `va`.
    ///
    /// Used for file-backed `mmap` of `/dev/fb0`: the VFS returns the physical
    /// window via [`crate::FileTable::mmap`], the runner installs the pages.
    /// Runners without device-mapping support return [`Errno::NoSys`].
    fn map_phys(&mut self, _va: u64, _phys: u64, _len: u64, _prot: u64) -> Result<(), Errno> {
        Err(Errno::NoSys)
    }

    /// Remove a mapping previously installed with [`UserMemory::map_anon`] or
    /// [`UserMemory::map_phys`].
    ///
    /// The default is a no-op so runners that map on demand keep working.
    fn unmap(&mut self, _va: u64, _len: u64) -> Result<(), Errno> {
        Ok(())
    }
}
