//! QEMU proof for the rkos `std` port, phase D.
//!
//! 1. `Instant::now()` twice around a `thread::sleep` → monotonic delta.
//! 2. `SystemTime::now()` against `UNIX_EPOCH` → PL031 RTC wall clock.
//! 3. `SystemTime` arithmetic (`checked_add_duration` / `sub_time`).
//! 4. `Command::new("/apps/std-hello.elf").arg(...).output()` → clone + execve
//!    + pipe capture + `wait4` status. The child receives argv/env, prints to
//!    the pipe and exits 0.
//!
//! Prints one stable marker (`STD-TIME-DEMO OK`) that the QEMU test greps.

#![feature(rt)]
#![feature(restricted_std)]

use std::io::Write;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use core::arch::asm;

fn main() {
    let start = Instant::now();
    std::thread::sleep(Duration::from_millis(20));
    let elapsed = start.elapsed();
    println!(
        "std-time-demo: instant delta = {}.{:09}s (>= 20 ms: {})",
        elapsed.as_secs(),
        elapsed.subsec_nanos(),
        elapsed >= Duration::from_millis(20)
    );

    let now = SystemTime::now();
    match now.duration_since(UNIX_EPOCH) {
        Ok(since_epoch) => {
            println!(
                "std-time-demo: unix = {}.{:09}",
                since_epoch.as_secs(),
                since_epoch.subsec_nanos()
            );
            let later = now.checked_add(Duration::from_secs(1)).unwrap();
            println!(
                "std-time-demo: now+1s-now = {:?}",
                later.duration_since(now).unwrap()
            );
        }
        Err(error) => println!("std-time-demo: before epoch by {:?}", error),
    }

    println!("std-time-demo: spawning /apps/std-hello.elf via Command/output");
    let output = Command::new("/apps/std-hello.elf")
        .arg("--from-parent")
        .arg("second-arg")
        .env("RKOS_DEMO", "1")
        .output()
        .expect("std-hello spawn failed");

    println!("std-time-demo: child status = {}", output.status);
    println!("std-time-demo: child exit code = {:?}", output.status.code());
    let text = String::from_utf8_lossy(&output.stdout);
    print!("std-time-demo: child stdout begin\n{text}std-time-demo: child stdout end\n");
    if !output.stderr.is_empty() {
        print!(
            "std-time-demo: child stderr = {:?}\n",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let ok = output.status.success()
        && text.contains("std-hello: hello from std")
        && text.contains("std-hello: args = 3")
        && text.contains("--from-parent")
        && text.contains("std-hello: allocator ok")
        && elapsed >= Duration::from_millis(20);
    if !ok {
        println!("STD-TIME-DEMO FAIL");
        std::process::exit(1);
    }

    // Also exercise the explicit spawn + wait + ChildStdout path (the task
    // asks for a spawned child whose output is read through a pipe).
    let mut child = Command::new("/apps/std-hello.elf")
        .arg("--direct-pipe")
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("direct spawn failed");
    let status = child.wait().expect("wait failed");
    let mut piped = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        std::io::Read::read_to_string(&mut stdout, &mut piped).expect("pipe read failed");
    }
    println!(
        "std-time-demo: direct spawn status={} pipe_bytes={}",
        status,
        piped.len()
    );
    if !status.success() || !piped.contains("--direct-pipe") {
        println!("STD-TIME-DEMO FAIL (direct spawn)");
        std::process::exit(1);
    }

    let _ = std::io::stdout().flush();
    println!("STD-TIME-DEMO OK");
}

/// EL0 entry point (see `std-hello`).
#[no_mangle]
pub unsafe extern "C" fn _start() -> ! {
    let sp: usize;
    unsafe {
        asm!("mov {}, sp", out(reg) sp, options(nomem, nostack));
    }
    let argc = unsafe { *(sp as *const isize) };
    let argv = (sp + core::mem::size_of::<usize>()) as *const *const u8;
    let code = std::rt::lang_start::<()>(main, argc, argv, 0);
    std::process::exit(code as i32)
}
