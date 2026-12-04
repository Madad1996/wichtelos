//! Minimal userland TCP echo server built with Rust `std` for `aarch64-rkos`.
//!
//! This is the end-to-end proof for the std network PAL: the program uses
//! `std::net::TcpListener`/`TcpStream` (no raw syscalls), listens on
//! `0.0.0.0:5555` and echoes every line. QEMU forwards the port to the host
//! (`-netdev user,hostfwd=tcp:127.0.0.1:5555-:5555`).
//!
//! While the kernel has no `AF_INET` sockets the bind fails with
//! `EAFNOSUPPORT`/`ENOSYS`; the program reports that on stdout and exits with
//! status 3, which `scripts/std-net-test.sh` turns into SKIP (not FAIL).
//!
//! The `_start` shim mirrors `std-port/probe/src/main.rs`: rkos has no CRT, so
//! the EL0 entry must read `argc`/`argv` from the initial stack itself.

#![feature(restricted_std, rt)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

const PORT: u16 = 5555;

fn echo(mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let mut buffer = [0u8; 1024];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                if stream.write_all(&buffer[..n]).is_err() {
                    break;
                }
                let _ = stream.flush();
            }
            Err(_) => break,
        }
    }
}

fn main() {
    let listener = match TcpListener::bind(("0.0.0.0", PORT)) {
        Ok(listener) => listener,
        Err(err) => {
            println!("std-net: bind failed: {err} (kind={:?})", err.kind());
            std::process::exit(3);
        }
    };
    println!("std-net: tcp echo auf {PORT} bereit");
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => echo(stream),
            Err(err) => {
                println!("std-net: accept failed: {err}");
                break;
            }
        }
    }
}

/// EL0 entry point: read `argc`/`argv` from the Linux-style initial stack.
#[no_mangle]
pub unsafe extern "C" fn _start() -> ! {
    use core::arch::asm;
    let sp: usize;
    unsafe {
        asm!("mov {}, sp", out(reg) sp, options(nomem, nostack));
    }
    let argc = unsafe { *(sp as *const isize) };
    let argv = (sp + core::mem::size_of::<usize>()) as *const *const u8;
    let code = std::rt::lang_start::<()>(main, argc, argv, 0);
    std::process::exit(code as i32)
}
