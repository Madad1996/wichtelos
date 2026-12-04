//! `std::env` on rkos: `envp` from the initial EL0 stack.
//!
//! `envp` follows the `argv` NULL terminator (`argv + argc + 1`). The
//! environment is read-only for now: `setenv`/`unsetenv` return
//! `Unsupported`, matching a platform where the kernel does not manage an
//! environment block yet.

#![allow(dead_code)]

use crate::ffi::{CStr, OsStr, OsString};
use crate::fmt;
use crate::io;
use crate::string::String;
use crate::vec::Vec;

/// First `envp` entry of the initial stack (`argv + argc + 1`).
fn environ() -> *const *const u8 {
    let (argc, argv) = super::args::raw();
    if argv.is_null() || argc < 0 {
        return core::ptr::null();
    }
    // SAFETY: `argv` points to `argc` entries followed by a NULL terminator;
    // one more entry is the start of `envp` (or the NULL itself).
    unsafe { argv.add(argc as usize + 1) }
}

fn collect() -> Vec<(OsString, OsString)> {
    let mut out = Vec::new();
    let environ = environ();
    if environ.is_null() {
        return out;
    }
    let mut cursor = environ;
    loop {
        // SAFETY: envp is a NULL-terminated array of C strings.
        let ptr = unsafe { *cursor };
        if ptr.is_null() {
            break;
        }
        let entry = unsafe { CStr::from_ptr(ptr) }.to_bytes();
        if let Some(eq) = entry.iter().position(|&b| b == b'=') {
            let key = String::from_utf8_lossy(&entry[..eq]).into_owned();
            let value = String::from_utf8_lossy(&entry[eq + 1..]).into_owned();
            out.push((key.into(), value.into()));
        }
        cursor = unsafe { cursor.add(1) };
    }
    out
}

/// Iterator over `(key, value)` pairs (`std::env::Vars` inner type).
pub struct Env {
    iter: crate::vec::IntoIter<(OsString, OsString)>,
}

impl fmt::Debug for Env {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter.as_slice().iter()).finish()
    }
}

impl Iterator for Env {
    type Item = (OsString, OsString);

    #[inline]
    fn next(&mut self) -> Option<(OsString, OsString)> {
        self.iter.next()
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.iter.size_hint()
    }
}

/// Initialise the environment view. The pointer is taken from the initial
/// stack on demand, so this only validates that `argv` was captured.
///
/// # Safety
/// See [`super::args::init`].
pub unsafe fn init(_argc: isize, _argv: *const *const u8) {}

/// Return all environment variables.
pub fn env() -> Env {
    Env { iter: collect().into_iter() }
}

/// Look up one variable.
pub fn getenv(key: &OsStr) -> Option<OsString> {
    let key = key.to_str()?;
    collect()
        .into_iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

/// Setting variables is not supported yet (no kernel environment block).
///
/// # Safety
/// Same contract as the unix implementation (no concurrent `env` reads).
pub unsafe fn setenv(_key: &OsStr, _value: &OsStr) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

/// Unsetting variables is not supported yet.
///
/// # Safety
/// Same contract as the unix implementation.
pub unsafe fn unsetenv(_key: &OsStr) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}
