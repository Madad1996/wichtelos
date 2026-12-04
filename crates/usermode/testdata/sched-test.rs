//! Parent/child scheduling check: while the parent sleeps, the child must get
//! CPU and yield back when it blocks (nested runner via `run_runnable`).

use std::ffi::CString;
use std::io::Write;
use std::time::Duration;

const SYS_CLONE: usize = 220;
const SYS_EXECVE: usize = 221;
const SYS_WAIT4: usize = 260;
const SIGCHLD: usize = 17;

unsafe fn syscall5(nr: usize, a0: usize, a1: usize, a2: usize, a3: usize, a4: usize) -> isize {
    let r: isize;
    core::arch::asm!("svc #0", in("x8") nr, inout("x0") a0 => r,
        in("x1") a1, in("x2") a2, in("x3") a3, in("x4") a4, options(nostack));
    r
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--child") {
        println!("sched-test: child start");
        let _ = std::io::stdout().flush();
        for index in 0..3 {
            println!("sched-test: child tick {index}");
            let _ = std::io::stdout().flush();
            std::thread::sleep(Duration::from_millis(30));
        }
        println!("sched-test: child done");
        let _ = std::io::stdout().flush();
        std::process::exit(0);
    }

    let child = unsafe { syscall5(SYS_CLONE, SIGCHLD, 0, 0, 0, 0) };
    if child < 0 {
        println!("sched-test: clone failed {child}");
        std::process::exit(1);
    }
    if child == 0 {
        let path = CString::new("/system/child").unwrap();
        let arg0 = CString::new("/system/child").unwrap();
        let argv = [arg0.as_ptr(), std::ptr::null()];
        let env: [*const u8; 1] = [std::ptr::null()];
        unsafe {
            syscall5(
                SYS_EXECVE,
                path.as_ptr() as usize,
                argv.as_ptr() as usize,
                env.as_ptr() as usize,
                0,
                0,
            );
        }
        println!("sched-test: child execve failed");
        std::process::exit(127);
    }
    println!("sched-test: parent sees child {child}");
    for index in 0..8 {
        println!("sched-test: parent tick {index}");
        std::thread::sleep(Duration::from_millis(40));
    }
    let mut status: i32 = 0;
    let reaped = unsafe {
        syscall5(
            SYS_WAIT4,
            u64::MAX as usize,
            &mut status as *mut i32 as usize,
            0,
            0,
            0,
        )
    };
    println!("sched-test: wait4 -> {reaped} status={status:#x}");
    if reaped == -1 {
        println!("sched-test: FAIL no child reaped");
        std::process::exit(1);
    }
    println!("sched-test: OK");
}
