//! `std::env::args` on rkos: `argv` from the initial EL0 stack.
//!
//! The kernel writes the Linux initial-stack layout when it starts an EL0
//! process (`crates/usermode/src/stack.rs`):
//!
//! ```text
//! SP -> argc
//!       argv[0..argc], NULL
//!       envp[...], NULL
//!       auxv...
//! ```
//!
//! The current kernel launcher does not pass application arguments yet, so
//! `args()` is empty when `argc == 0`; the implementation already handles
//! real arguments as soon as the launcher forwards them.

#![allow(dead_code)]

use core::sync::atomic::{AtomicIsize, AtomicPtr, Ordering};

use crate::ffi::{CStr, OsString};
use crate::fmt;
use crate::string::String;
use crate::vec::Vec;

static ARGC: AtomicIsize = AtomicIsize::new(0);
static ARGV: AtomicPtr<*const u8> = AtomicPtr::new(core::ptr::null_mut());

/// Store the initial `argc`/`argv` pointers (called from `pal::init`).
///
/// # Safety
/// `argv` must point to at least `argc` valid pointers, valid for the process
/// lifetime.
pub unsafe fn init(argc: isize, argv: *const *const u8) {
    ARGC.store(argc.max(0), Ordering::Relaxed);
    ARGV.store(argv as *mut *const u8, Ordering::Relaxed);
}

/// The raw `(argc, argv)` captured at startup (used by [`super::env`]).
pub(crate) fn raw() -> (isize, *const *const u8) {
    (ARGC.load(Ordering::Relaxed), ARGV.load(Ordering::Relaxed))
}

/// Iterator over the process arguments (`std::env::Args` inner type).
pub struct Args {
    iter: crate::vec::IntoIter<OsString>,
}

impl fmt::Debug for Args {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.iter.as_slice().fmt(f)
    }
}

/// Return the command line arguments.
pub fn args() -> Args {
    let (argc, argv) = raw();
    let mut values = Vec::with_capacity(argc as usize);
    if !argv.is_null() {
        for index in 0..argc {
            // SAFETY: the kernel guarantees `argv[0..argc]` are valid C
            // string pointers; a NULL entry terminates the list.
            let ptr = unsafe { argv.offset(index).read() };
            if ptr.is_null() {
                break;
            }
            // SAFETY: non-null argv entries are NUL-terminated C strings.
            let bytes = unsafe { CStr::from_ptr(ptr) }.to_bytes();
            values.push(String::from_utf8_lossy(bytes).into_owned().into());
        }
    }
    Args { iter: values.into_iter() }
}

impl Iterator for Args {
    type Item = OsString;

    #[inline]
    fn next(&mut self) -> Option<OsString> {
        self.iter.next()
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.iter.size_hint()
    }
}

impl DoubleEndedIterator for Args {
    #[inline]
    fn next_back(&mut self) -> Option<OsString> {
        self.iter.next_back()
    }
}

impl ExactSizeIterator for Args {
    #[inline]
    fn len(&self) -> usize {
        self.iter.len()
    }
}
