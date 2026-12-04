//! Optional `/dev/snd` audio: mixer + 20 ms chunks.
use core::arch::asm;
use rkos_audio::{Audio, Sound};
use rkos_linux_abi::abi::NR;

unsafe fn syscall3(nr: u64, a0: u64, a1: u64, a2: u64) -> i64 {
    let ret: i64;
    unsafe {
        asm!("svc #0", in("x8") nr, inlateout("x0") a0 => ret, in("x1") a1, in("x2") a2, options(nostack));
    }
    ret
}

unsafe fn syscall4(nr: u64, a0: u64, a1: u64, a2: u64, a3: u64) -> i64 {
    let ret: i64;
    unsafe {
        asm!("svc #0", in("x8") nr, inlateout("x0") a0 => ret, in("x1") a1, in("x2") a2, in("x3") a3, options(nostack));
    }
    ret
}

struct Out {
    fd: i32,
    mixer: Audio,
    last: u64,
}

static mut OUT: Option<Out> = None;

fn open() -> Option<i32> {
    let path = b"/dev/snd\0";
    let fd = unsafe {
        syscall4(
            NR::openat,
            (-100i64) as u64,
            path.as_ptr() as u64,
            1 | 0o4000,
            0,
        )
    };
    (fd >= 0).then_some(fd as i32)
}

pub fn play(sound: Sound) {
    unsafe {
        let out = (&raw mut OUT).as_mut().and_then(|slot| slot.as_mut());
        if out.is_none() {
            let Some(fd) = open() else { return };
            OUT = Some(Out {
                fd,
                mixer: Audio::new(),
                last: 0,
            });
        }
        if let Some(out) = (&raw mut OUT).as_mut().and_then(|slot| slot.as_mut()) {
            let _ = out.mixer.play(sound);
        }
    }
}

pub fn set_volume(volume: u8) {
    unsafe {
        if let Some(out) = (&raw mut OUT).as_mut().and_then(|slot| slot.as_mut()) {
            out.mixer
                .set_volume((volume.min(100) as u16 * 255 / 100) as u8);
        }
    }
}

pub fn pump() {
    let now = unsafe { clock_gettime() } / 1_000_000;
    tick(now);
}

unsafe fn clock_gettime() -> u64 {
    let mut ts = [0u8; 16];
    let ret = syscall3(NR::clock_gettime, 1, ts.as_mut_ptr() as u64, 0);
    if ret < 0 {
        return 0;
    }
    let sec = u64::from_le_bytes(ts[0..8].try_into().unwrap_or([0; 8]));
    let nsec = u64::from_le_bytes(ts[8..16].try_into().unwrap_or([0; 8]));
    sec.saturating_mul(1_000_000_000).saturating_add(nsec)
}

pub fn tick(now: u64) {
    unsafe {
        let Some(out) = (&raw mut OUT).as_mut().and_then(|slot| slot.as_mut()) else {
            return;
        };
        if !out.mixer.active() || now.saturating_sub(out.last) < 20 {
            return;
        }
        out.last = now;
        let mut samples = [0i16; 960 * 2];
        out.mixer.mix_into(&mut samples);
        let bytes = core::slice::from_raw_parts(samples.as_ptr() as *const u8, samples.len() * 2);
        syscall3(
            NR::write,
            out.fd as u64,
            bytes.as_ptr() as u64,
            bytes.len() as u64,
        );
    }
}
