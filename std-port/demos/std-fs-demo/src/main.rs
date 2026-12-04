//! `std-fs-demo`: proves the rkos `std::fs` PAL inside a real EL0 process.
//!
//! `/system/start` in a demo package, so the kernel runs it before any
//! desktop: read `/etc/motd`, write/read `/tmp/x`, list `/apps`, probe the
//! known syscall gaps, then print `STD-FS-DEMO OK`.
//!
#![feature(restricted_std, rt)]

use core::arch::asm;

fn main() {
    let mut failures = 0u32;
    println!("STD-FS-DEMO start");

    match std::fs::read_to_string("/etc/motd") {
        Ok(motd) => println!("motd: {}", motd.trim_end()),
        Err(error) => {
            failures += 1;
            println!("motd: FAIL {error:?}");
        }
    }

    if let Err(error) = std::fs::write("/tmp/x", b"hello from std::fs\n") {
        failures += 1;
        println!("write /tmp/x: FAIL {error:?}");
    } else {
        match std::fs::read("/tmp/x") {
            Ok(bytes) if bytes == b"hello from std::fs\n" => println!("tmp roundtrip: ok"),
            Ok(bytes) => {
                failures += 1;
                println!("tmp roundtrip: FAIL {:?}", String::from_utf8_lossy(&bytes));
            }
            Err(error) => {
                failures += 1;
                println!("read /tmp/x: FAIL {error:?}");
            }
        }
    }

    match std::fs::read_dir("/apps") {
        Ok(entries) => {
            let mut names = Vec::new();
            for entry in entries {
                match entry {
                    Ok(entry) => names.push(entry.file_name().to_string_lossy().into_owned()),
                    Err(error) => {
                        failures += 1;
                        println!("readdir entry: FAIL {error:?}");
                    }
                }
            }
            names.sort();
            println!("apps: {names:?}");
        }
        Err(error) => {
            failures += 1;
            println!("readdir /apps: FAIL {error:?}");
        }
    }

    // Known kernel gaps must surface as ENOSYS/Unsupported, not hang or lie.
    match std::fs::metadata("/etc/motd") {
        Ok(meta) => println!("metadata: size={} (gap closed)", meta.len()),
        Err(error) => println!("metadata: {:?} (known kernel gap)", error.kind()),
    }
    match std::fs::create_dir("/tmp/demo-dir") {
        Ok(()) => println!("mkdirat: ok (gap closed)"),
        Err(error) => println!("mkdirat: {:?} (known kernel gap)", error.kind()),
    }

    if failures == 0 {
        println!("STD-FS-DEMO OK");
        std::process::exit(0)
    } else {
        println!("STD-FS-DEMO FAIL ({failures})");
        std::process::exit(1)
    }
}

#[no_mangle]
pub unsafe extern "C" fn _start() -> ! {
    let sp: usize;
    // SAFETY: the kernel enters with the Linux initial stack.
    unsafe {
        asm!("mov {}, sp", out(reg) sp, options(nomem, nostack));
    }
    let argc = unsafe { *(sp as *const isize) };
    let argv = (sp + core::mem::size_of::<usize>()) as *const *const u8;
    // SAFETY: argc/argv point into the initial stack the kernel built.
    let code = std::rt::lang_start::<()>(main, argc, argv, 0);
    std::process::exit(code as i32)
}
