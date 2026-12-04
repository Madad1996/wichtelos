//! Pure `argv`/`envp` construction for [`super::Command`].
//!
//! Kept free of syscalls and io so the host test crate can include this file
//! verbatim (`std-port/host-tests`) and check argument and environment
//! building without booting rkos.

use crate::collections::BTreeMap;
use crate::ffi::{CString, OsStr, OsString};
use crate::vec::Vec;

/// Convert an `OsStr` to a `CString`, flagging interior NUL bytes.
///
/// A NUL cannot be represented in `execve(2)` strings. Instead of panicking
/// (the `std` contract is to report `InvalidInput` from `spawn`), the caller
/// records the flag and a placeholder is used so the remaining diagnostics
/// still work.
pub fn os2c(value: &OsStr, saw_nul: &mut bool) -> CString {
    match CString::new(value.as_encoded_bytes()) {
        Ok(cstring) => cstring,
        Err(_) => {
            *saw_nul = true;
            CString::new("<string-with-nul>").expect("literal has no NUL")
        }
    }
}

/// Build `argv` (`argv[0]` is the program name, followed by the arguments).
pub fn argv(program: &OsStr, args: &[OsString], saw_nul: &mut bool) -> Vec<CString> {
    let mut argv = Vec::with_capacity(args.len() + 1);
    argv.push(os2c(program, saw_nul));
    for arg in args {
        argv.push(os2c(arg, saw_nul));
    }
    argv
}

/// Build `envp` entries (`KEY=VALUE`) from the captured environment.
///
/// `env` is the fully resolved map from [`crate::sys::process::CommandEnv`]
/// (`env_clear` and per-key overrides are already applied). BTreeMap order is
/// stable, which makes the host test deterministic.
pub fn envp(env: BTreeMap<OsString, OsString>, saw_nul: &mut bool) -> Vec<CString> {
    let mut result = Vec::with_capacity(env.len());
    for (key, value) in env {
        let mut entry = key.as_encoded_bytes().to_vec();
        entry.push(b'=');
        entry.extend_from_slice(value.as_encoded_bytes());
        match CString::new(entry) {
            Ok(cstring) => result.push(cstring),
            Err(_) => *saw_nul = true,
        }
    }
    result
}

/// A NULL-terminated array of pointers for `execve(2)`.
///
/// The caller keeps `items` alive across the syscall; the returned vector only
/// holds borrows.
pub fn pointer_array(items: &[CString]) -> Vec<*const u8> {
    let mut pointers = Vec::with_capacity(items.len() + 1);
    for item in items {
        pointers.push(item.as_ptr() as *const u8);
    }
    pointers.push(core::ptr::null());
    pointers
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(value: &str) -> OsString {
        OsString::from(value)
    }

    #[test]
    fn argv_starts_with_the_program_and_keeps_order() {
        let mut nul = false;
        let args = [os("--flag"), os("value")];
        let argv = argv(OsStr::new("/apps/std-hello.elf"), &args, &mut nul);
        assert!(!nul);
        let strings: Vec<&str> = argv.iter().map(|c| c.to_str().unwrap()).collect();
        assert_eq!(strings, ["/apps/std-hello.elf", "--flag", "value"]);
    }

    #[test]
    fn envp_is_sorted_and_uses_key_equals_value() {
        let mut env = BTreeMap::new();
        env.insert(os("PATH"), os("/apps:/bin"));
        env.insert(os("RKOS"), os("1"));
        let mut nul = false;
        let entries: Vec<String> = envp(env, &mut nul)
            .iter()
            .map(|c| c.to_str().unwrap().to_string())
            .collect();
        assert!(!nul);
        assert_eq!(entries, ["PATH=/apps:/bin", "RKOS=1"]);
    }

    #[test]
    fn interior_nul_is_reported_not_panicked() {
        let mut nul = false;
        let bad = os("a\0b");
        let _ = os2c(&bad, &mut nul);
        assert!(nul);

        let mut nul = false;
        let mut env = BTreeMap::new();
        env.insert(os("K"), os("a\0b"));
        let _ = envp(env, &mut nul);
        assert!(nul);
    }

    #[test]
    fn pointer_array_is_null_terminated() {
        let items = [CString::new("a").unwrap(), CString::new("b").unwrap()];
        let pointers = pointer_array(&items);
        assert_eq!(pointers.len(), 3);
        assert_eq!(pointers[2], core::ptr::null());
        // SAFETY: the pointers originate from live `CString`s in `items`.
        unsafe {
            assert_eq!(core::ffi::CStr::from_ptr(pointers[0] as *const _).to_bytes(), b"a");
            assert_eq!(core::ffi::CStr::from_ptr(pointers[1] as *const _).to_bytes(), b"b");
        }
    }
}
