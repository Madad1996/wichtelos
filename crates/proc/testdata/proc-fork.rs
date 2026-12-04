//! Userland acceptance program for the kernel process layer (`rkos-proc`).
//!
//! Runs as `/system/start` in a *test* RKPK package (never in the real image):
//!
//! 1. `fork()` (aarch64 `clone(SIGCHLD, 0, 0, 0, 0)`),
//! 2. the child `execve`s `/apps/proc-exit.elf`, which exits with 42,
//! 3. the parent `wait4`s it and reports the decoded status,
//! 4. a second `fork` + `execve` of a **missing** file must fail with `ENOENT`,
//!    and the child then exits with 9 so the parent can reap it too,
//! 5. the parent exits with 0.
//!
//! Built like `crates/usermode/testdata/phase-b.rs`:
//! `rustc --target aarch64-unknown-linux-musl -O -C panic=abort \
//!        -C strip=symbols -C linker=aarch64-linux-gnu-gcc`.

use std::ffi::CString;
use std::io::{self, Write};

const SYS_CLONE: usize = 220;
const SYS_EXECVE: usize = 221;
const SYS_WAIT4: usize = 260;
const SIGCHLD: usize = 17;
/// `WNOHANG` is not needed here: the child runs while the parent waits.
const WNOHANG: usize = 1;

/// Raw Linux/AArch64 syscall with four arguments.
///
/// The kernel preserves `x1..x7`; only `x0` carries the result.
fn syscall4(number: usize, a0: usize, a1: usize, a2: usize, a3: usize) -> isize {
    let result: isize;
    // SAFETY: the kernel ABI (x8 = number, x0..x5 = arguments, x0 = result).
    unsafe {
        core::arch::asm!(
            "svc #0",
            in("x8") number,
            inlateout("x0") a0 => result,
            in("x1") a1,
            in("x2") a2,
            in("x3") a3,
            options(nostack)
        );
    }
    result
}

fn fork() -> isize {
    syscall4(SYS_CLONE, SIGCHLD, 0, 0, 0)
}

fn wait4(pid: i32, status: &mut i32, options: usize) -> isize {
    syscall4(
        SYS_WAIT4,
        pid as usize,
        status as *mut i32 as usize,
        options,
        0,
    )
}

fn execve(path: &str, argv: &[&str]) -> isize {
    let path = match CString::new(path) {
        Ok(path) => path,
        Err(_) => return -22, // EINVAL
    };
    let mut strings: Vec<CString> = Vec::new();
    for argument in argv {
        match CString::new(*argument) {
            Ok(value) => strings.push(value),
            Err(_) => return -22,
        }
    }
    let mut pointers: Vec<usize> = strings.iter().map(|s| s.as_ptr() as usize).collect();
    pointers.push(0);
    syscall4(
        SYS_EXECVE,
        path.as_ptr() as usize,
        pointers.as_ptr() as usize,
        0,
        0,
    )
}

fn flush() {
    let _ = io::stdout().flush();
}

fn main() {
    println!("PROC-TEST: start");
    flush();

    let child = fork();
    if child == 0 {
        println!("PROC-TEST: child runs, execve /apps/proc-exit.elf");
        flush();
        let error = execve("/apps/proc-exit.elf", &["proc-exit"]);
        // Only reached when execve failed.
        println!("PROC-TEST: child execve failed: {}", error);
        flush();
        std::process::exit(3);
    }
    if child < 0 {
        println!("PROC-TEST: fork failed: {}", child);
        flush();
        std::process::exit(1);
    }
    println!("PROC-TEST: parent sees child pid {}", child);
    flush();

    let mut status = 0i32;
    let reaped = wait4(child as i32, &mut status, 0);
    let exited = status & 0x7f == 0;
    let code = (status >> 8) & 0xff;
    println!(
        "PROC-TEST: wait4 -> {} status=0x{:x} exited={} code={}",
        reaped, status, exited, code
    );
    flush();

    // A missing image must fail with ENOENT and leave the child alive to exit.
    let missing = fork();
    if missing == 0 {
        let error = execve("/apps/does-not-exist.elf", &["missing"]);
        println!("PROC-TEST: missing execve error {} (ENOENT=-2)", error);
        flush();
        std::process::exit(9);
    }
    if missing < 0 {
        println!("PROC-TEST: second fork failed: {}", missing);
        flush();
        std::process::exit(1);
    }
    let mut second = 0i32;
    let reaped = wait4(missing as i32, &mut second, 0);
    println!(
        "PROC-TEST: second wait4 -> {} status=0x{:x}",
        reaped, second
    );
    flush();

    // WNOHANG with no child left must return ECHILD, not block.
    let mut third = 0i32;
    let none = wait4(-1, &mut third, WNOHANG);
    println!("PROC-TEST: wait4(-1, WNOHANG) with no children -> {}", none);
    println!("PROC-TEST: done");
    flush();
    std::process::exit(0);
}
