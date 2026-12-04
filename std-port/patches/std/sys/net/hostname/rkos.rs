//! `hostname()` for rkos: `/etc/hostname`, falling back to `"rkos"`.

use crate::ffi::OsString;
use crate::io;
use crate::string::String;

/// Read the host name from the file system.
pub fn hostname() -> io::Result<OsString> {
    let bytes = crate::sys::pal::rkos::net::resolve::hostname();
    Ok(OsString::from(String::from_utf8_lossy(&bytes).into_owned()))
}
