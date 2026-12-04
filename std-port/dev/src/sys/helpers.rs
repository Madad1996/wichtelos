//! Stand-in for `std::sys::helpers`.

use crate::ffi::{CStr, CString};
use crate::io;
use crate::path::Path;

pub fn run_path_with_cstr<T>(path: &Path, f: &dyn Fn(&CStr) -> io::Result<T>) -> io::Result<T> {
    let bytes = path.as_os_str().as_encoded_bytes();
    if bytes.contains(&0) {
        return Err(io::Error::from_raw_os_error(22 /* EINVAL */));
    }
    match CString::new(bytes) {
        Ok(c) => f(&c),
        Err(_) => Err(io::Error::from_raw_os_error(22 /* EINVAL */)),
    }
}
