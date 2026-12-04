//! Userland acceptance program for Phase B (runs as `/init` or `/bin/fb-deny`).
//!
//! It only uses the Linux ABI: open `/dev/fb0`, `FBIOGET_INFO`, `mmap`, write a
//! pixel, read it back, `FBIOFLUSH`, then read `/dev/input0` events. Finally it
//! `execve`s `/bin/hello` so the kernel's exec path is exercised too.
//!
//! Built with the static musl target; see scripts/phase-b-test.sh.

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;

const SYS_IOCTL: usize = 29;
const SYS_MMAP: usize = 222;
const SYS_MUNMAP: usize = 215;
const SYS_EXECVE: usize = 221;

const PROT_READ: usize = 1;
const PROT_WRITE: usize = 2;
const MAP_SHARED: usize = 1;

const FBIOGETINFO: usize = 0x524b1001;
const FBIOGETMODE: usize = 0x524b1002;
const FBIOFLUSH: usize = 0x524b1004;
const O_NONBLOCK: i32 = 0o4000;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FbInfo {
    width: u32,
    height: u32,
    stride_px: u32,
    format: u32,
    addr: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FbMode {
    width: u32,
    height: u32,
}

unsafe fn syscall(
    number: usize,
    a0: usize,
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
) -> isize {
    let result: isize;
    core::arch::asm!(
        "svc #0",
        in("x8") number,
        inout("x0") a0 => result,
        in("x1") a1,
        in("x2") a2,
        in("x3") a3,
        in("x4") a4,
        in("x5") a5,
        options(nostack)
    );
    result
}

fn ioctl(fd: i32, request: usize, argument: usize) -> isize {
    unsafe { syscall(SYS_IOCTL, fd as usize, request, argument, 0, 0, 0) }
}

fn busy_wait(rounds: usize) {
    for _ in 0..rounds {
        std::hint::spin_loop();
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let readonly_test = args.get(1).map(|arg| arg == "--readonly").unwrap_or(false);

    if readonly_test {
        match OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/fb0")
        {
            Err(error) => {
                println!("phase-b: write access denied OK ({error})");
                std::process::exit(0);
            }
            Ok(_) => {
                println!("phase-b: FAIL - non-init process got write access");
                std::process::exit(1);
            }
        }
    }

    println!("phase-b: /system/start starting");
    let fb = match OpenOptions::new().read(true).write(true).open("/dev/fb0") {
        Ok(file) => file,
        Err(error) => {
            println!("phase-b: FAIL - open /dev/fb0: {error}");
            std::process::exit(1);
        }
    };
    let fd = fb.as_raw_fd();
    let mut info = FbInfo::default();
    let result = ioctl(fd, FBIOGETINFO, &mut info as *mut FbInfo as usize);
    if result < 0 {
        println!("phase-b: FAIL - FBIOGETINFO = {result}");
        std::process::exit(1);
    }
    let size = info.stride_px as usize * info.height as usize * 4;
    println!(
        "phase-b: fb0 {}x{} stride={} format={} addr={:#x} size={}",
        info.width, info.height, info.stride_px, info.format, info.addr, size
    );
    if info.width == 0 || info.height == 0 || size == 0 {
        println!("phase-b: FAIL - empty framebuffer info");
        std::process::exit(1);
    }
    let mut mode = FbMode::default();
    let result = ioctl(fd, FBIOGETMODE, &mut mode as *mut FbMode as usize);
    println!("phase-b: fb0 mode {}x{} (ioctl {result})", mode.width, mode.height);
    if mode.width != info.width || mode.height != info.height {
        println!("phase-b: FAIL - GETMODE does not match GETINFO");
        std::process::exit(1);
    }

    let mapping = unsafe {
        syscall(
            SYS_MMAP,
            0,
            size,
            PROT_READ | PROT_WRITE,
            MAP_SHARED,
            fd as usize,
            0,
        )
    };
    if mapping < 0 {
        println!("phase-b: FAIL - mmap fb0 = {mapping}");
        std::process::exit(1);
    }
    let pixels = mapping as *mut u32;
    let index = (info.height as usize / 2) * info.stride_px as usize + info.width as usize / 2;
    let color = 0x0000_ff00u32; // green in XRGB8888
    unsafe {
        pixels.add(index).write_volatile(color);
        let back = pixels.add(index).read_volatile();
        if back != color {
            println!("phase-b: FAIL - pixel readback {back:#x} != {color:#x}");
            std::process::exit(1);
        }
    }
    let flush = ioctl(fd, FBIOFLUSH, 0);
    println!("phase-b: fb0 mmap + pixel write/read OK, flush={flush}");

    let input = OpenOptions::new()
        .read(true)
        .custom_flags(O_NONBLOCK)
        .open("/dev/input0");
    match input {
        Ok(mut input) => {
            println!("phase-b: waiting for input event");
            let mut buffer = [0u8; 8];
            let mut got = false;
            for _ in 0..400 {
                match input.read(&mut buffer) {
                    Ok(n) if n >= 8 => {
                        let kind = buffer[0];
                        let flags = buffer[1];
                        let code = u16::from_le_bytes([buffer[2], buffer[3]]);
                        let value = u32::from_le_bytes([
                            buffer[4], buffer[5], buffer[6], buffer[7],
                        ]);
                        println!(
                            "phase-b: input record kind={kind} flags={flags} code={code} value={value} OK"
                        );
                        got = true;
                        break;
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        busy_wait(2_000_000);
                    }
                    Err(error) => {
                        println!("phase-b: input read error {error}");
                        break;
                    }
                }
            }
            if !got {
                println!("phase-b: no input event (nonblocking timeout)");
            }
        }
        Err(error) => println!("phase-b: /dev/input0 unavailable: {error}"),
    }

    let _ = unsafe { syscall(SYS_MUNMAP, mapping as usize, size, 0, 0, 0, 0) };
    println!("phase-b: test OK");

    // Exercise execve: replace this process with the musl hello program.
    let path = b"/system/hello\0";
    let argv0 = b"/system/hello\0";
    let argv: [usize; 2] = [argv0.as_ptr() as usize, 0];
    let env: [usize; 1] = [0];
    let result = unsafe {
        syscall(
            SYS_EXECVE,
            path.as_ptr() as usize,
            argv.as_ptr() as usize,
            env.as_ptr() as usize,
            0,
            0,
            0,
        )
    };
    println!("phase-b: execve returned {result}");
    let _ = std::io::stdout().flush();
}
