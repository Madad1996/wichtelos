//! cwd acceptance: chdir/getcwd and AT_FDCWD-relative openat, all via raw
//! syscalls (no std I/O, so the test never depends on musl TLS/errno).
//!
//! Built like `proc-fork.rs` and installed as `/apps/terminal.elf` in a test
//! package, so the DE spawns it as a child process.

const SYS_GETCWD: usize = 17;
const SYS_CHDIR: usize = 49;
const SYS_OPENAT: usize = 56;
const SYS_WRITE: usize = 64;
const SYS_EXIT: usize = 93;
const AT_FDCWD: u64 = -100i64 as u64;
const O_RDONLY: u64 = 0;

fn syscall4(number: usize, a0: u64, a1: u64, a2: u64, a3: u64) -> i64 {
    let result: i64;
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

fn write_out(text: &str) {
    let mut rest = text.as_bytes();
    while !rest.is_empty() {
        let result = syscall4(SYS_WRITE, 1, rest.as_ptr() as u64, rest.len() as u64, 0);
        if result <= 0 {
            return;
        }
        rest = &rest[result as usize..];
    }
}

fn write_num(mut value: i64) {
    let mut buffer = [0u8; 24];
    let mut index = buffer.len();
    let negative = value < 0;
    if negative {
        value = -value;
    }
    loop {
        index -= 1;
        buffer[index] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    if negative {
        index -= 1;
        buffer[index] = b'-';
    }
    if let Ok(text) = core::str::from_utf8(&buffer[index..]) {
        write_out(text);
    }
}

fn cstr(path: &'static str) -> (u64, &'static str) {
    (path.as_ptr() as u64, path)
}

fn main() {
    write_out("CWD-TEST: start\n");

    let (pointer, _) = cstr("/apps\0");
    let changed = syscall4(SYS_CHDIR, pointer, 0, 0, 0);
    write_out("CWD-TEST: chdir /apps -> ");
    write_num(changed);
    write_out("\n");

    let mut buffer = [0u8; 64];
    let length = syscall4(SYS_GETCWD, buffer.as_mut_ptr() as u64, 64, 0, 0);
    write_out("CWD-TEST: getcwd -> ");
    write_num(length);
    write_out(" (");
    if length > 0 {
        let end = buffer.iter().position(|byte| *byte == 0).unwrap_or(buffer.len());
        if let Ok(text) = core::str::from_utf8(&buffer[..end]) {
            write_out(text);
        }
    }
    write_out(")\n");

    let (relative, _) = cstr("terminal.elf\0");
    let fd = syscall4(SYS_OPENAT, AT_FDCWD, relative, O_RDONLY, 0);
    write_out("CWD-TEST: openat(\"terminal.elf\") -> ");
    write_num(fd);
    write_out(if fd >= 0 { " OK\n" } else { " FAIL\n" });

    let (up, _) = cstr("../apps/terminal.elf\0");
    let fd = syscall4(SYS_OPENAT, AT_FDCWD, up, O_RDONLY, 0);
    write_out("CWD-TEST: openat(\"../apps/terminal.elf\") -> ");
    write_num(fd);
    write_out(if fd >= 0 { " OK\n" } else { " FAIL\n" });

    let (missing, _) = cstr("missing.elf\0");
    let fd = syscall4(SYS_OPENAT, AT_FDCWD, missing, O_RDONLY, 0);
    write_out("CWD-TEST: openat(\"missing.elf\") -> ");
    write_num(fd);
    write_out(" (expected -2)\n");
    write_out("CWD-TEST: end\n");
    syscall4(SYS_EXIT, 0, 0, 0, 0);
}
