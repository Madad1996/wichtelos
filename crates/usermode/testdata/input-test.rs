//! Userland acceptance for `/dev/input0`: key press/release, pointer move,
//! button press/release and wheel in the 8-byte `rkos_hid::wire` format.

use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;

const O_NONBLOCK: i32 = 0o4000;
const SYS_CLOCK_GETTIME: usize = 113;
const CLOCK_REALTIME: usize = 0;

#[repr(C)]
#[derive(Default)]
struct Timespec {
    sec: i64,
    nsec: i64,
}

unsafe fn syscall2(number: usize, a0: usize, a1: usize) -> isize {
    let result: isize;
    core::arch::asm!(
        "svc #0",
        in("x8") number,
        inout("x0") a0 => result,
        in("x1") a1,
        options(nostack)
    );
    result
}

fn main() {
    let mut now = Timespec::default();
    let rc = unsafe {
        syscall2(
            SYS_CLOCK_GETTIME,
            CLOCK_REALTIME,
            &mut now as *mut Timespec as usize,
        )
    };
    println!("input-test: rtc rc={rc} sec={} nsec={}", now.sec, now.nsec);
    if now.sec < 1_700_000_000 {
        println!("input-test: FAIL - realtime clock is not the PL031 epoch");
        std::process::exit(1);
    }
    let mut input = match OpenOptions::new()
        .read(true)
        .custom_flags(O_NONBLOCK)
        .open("/dev/input0")
    {
        Ok(file) => file,
        Err(error) => {
            println!("input-test: FAIL open /dev/input0: {error}");
            std::process::exit(1);
        }
    };
    println!("input-test: waiting");
    let mut buffer = [0u8; 8];
    let mut move_seen = false;
    let mut press_seen = false;
    let mut release_seen = false;
    let mut key_down = false;
    let mut key_up = false;
    let mut wheel_seen = false;
    for _ in 0..6000 {
        match input.read(&mut buffer) {
            Ok(n) if n >= 8 => {
                let kind = buffer[0];
                let flags = buffer[1];
                let code = u16::from_le_bytes([buffer[2], buffer[3]]);
                let value = u32::from_le_bytes([buffer[4], buffer[5], buffer[6], buffer[7]]);
                println!(
                    "input-test: rec kind={kind} flags={flags:#x} code={code} value={value:#x}"
                );
                match kind {
                    1 => {
                        if flags & 1 != 0 {
                            key_down = true;
                        } else {
                            key_up = true;
                        }
                    }
                    2 => move_seen = true,
                    3 => {
                        if flags & 1 != 0 {
                            press_seen = true;
                        } else {
                            release_seen = true;
                        }
                    }
                    4 => wheel_seen = true,
                    _ => {}
                }
                if move_seen && press_seen && release_seen && key_down && key_up {
                    break;
                }
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                for _ in 0..1_500_000 {
                    std::hint::spin_loop();
                }
            }
            Err(error) => {
                println!("input-test: read error {error}");
                break;
            }
        }
    }
    println!(
        "input-test: move={move_seen} press={press_seen} release={release_seen} key_down={key_down} key_up={key_up} wheel={wheel_seen}"
    );
    if move_seen && press_seen && release_seen && key_down && key_up {
        println!("input-test: OK");
    } else {
        println!("input-test: incomplete");
        std::process::exit(1);
    }
}
