//! Userland acceptance for `/dev/snd`: query the PCM stream, set the volume,
//! play 200 ms 440 Hz and 200 ms 660 Hz as S16-LE stereo at 48 kHz.
//!
//! Runs as `/system/start` under the linux-abi kernel; the QEMU WAV backend
//! records the result (see `scripts/audio-test.sh`).

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::io::AsRawFd;

const SYS_IOCTL: usize = 29;

const RKIO_SND_INFO: u64 = 0x524b_2001;
const RKIO_SND_VOLUME: u64 = 0x524b_2002;
const RKSND_FORMAT_S16_LE: u16 = 0;

const RATE: u32 = 48_000;
const CHANNELS: usize = 2;
const CHUNK_FRAMES: usize = 480; // 10 ms

#[repr(C)]
#[derive(Default)]
struct RkSndInfo {
    rate: u32,
    channels: u16,
    format: u16,
    period_frames: u32,
    buffer_frames: u32,
}

unsafe fn syscall3(number: usize, a0: usize, a1: usize, a2: usize) -> isize {
    let result: isize;
    core::arch::asm!(
        "svc #0",
        in("x8") number,
        inout("x0") a0 => result,
        in("x1") a1,
        in("x2") a2,
        options(nostack)
    );
    result
}

fn ioctl(fd: i32, request: u64, argument: u64) -> isize {
    // SAFETY: the kernel validates the user pointer/size.
    unsafe { syscall3(SYS_IOCTL, fd as usize, request as usize, argument as usize) }
}

fn spin() {
    for _ in 0..2_000 {
        std::hint::spin_loop();
    }
}

fn write_tone(file: &mut File, freq: f32, ms: u32) -> bool {
    let frames = (RATE / 1000) * ms;
    let mut written = 0usize;
    let mut phase = 0.0f32;
    let step = core::f32::consts::TAU * freq / RATE as f32;
    while written < frames as usize {
        let count = CHUNK_FRAMES.min(frames as usize - written);
        let mut bytes = [0u8; CHUNK_FRAMES * 4];
        for index in 0..count {
            let sample = (phase.sin() * 0.35 * i16::MAX as f32) as i16;
            phase += step;
            let le = sample.to_le_bytes();
            bytes[index * 4..index * 4 + 2].copy_from_slice(&le);
            bytes[index * 4 + 2..index * 4 + 4].copy_from_slice(&le);
        }
        let target = count * CHANNELS * 2;
        let mut offset = 0usize;
        while offset < target {
            match file.write(&bytes[offset..target]) {
                Ok(0) => spin(),
                Ok(n) => offset += n,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => spin(),
                Err(error) => {
                    println!("snd-test: write error: {error}");
                    return false;
                }
            }
        }
        written += count;
    }
    true
}

fn main() {
    let mut file = match OpenOptions::new().write(true).open("/dev/snd") {
        Ok(file) => file,
        Err(error) => {
            println!("snd-test: FAIL open /dev/snd: {error}");
            std::process::exit(1);
        }
    };
    let fd = file.as_raw_fd();
    let mut info = RkSndInfo::default();
    let rc = ioctl(fd, RKIO_SND_INFO, &mut info as *mut RkSndInfo as u64);
    println!(
        "snd-test: info rc={rc} rate={} channels={} format={} period={} buffer={}",
        info.rate, info.channels, info.format, info.period_frames, info.buffer_frames
    );
    if rc < 0
        || info.rate != RATE
        || info.channels as usize != CHANNELS
        || info.format != RKSND_FORMAT_S16_LE
        || info.period_frames == 0
        || info.buffer_frames == 0
    {
        println!("snd-test: FAIL - stream info");
        std::process::exit(1);
    }
    let rc = ioctl(fd, RKIO_SND_VOLUME, 200);
    if rc < 0 {
        println!("snd-test: FAIL volume rc={rc}");
        std::process::exit(1);
    }
    println!("snd-test: waiting");
    if !write_tone(&mut file, 440.0, 200) {
        std::process::exit(1);
    }
    if !write_tone(&mut file, 660.0, 200) {
        std::process::exit(1);
    }
    // Let the last two periods drain while QEMU records them.
    for _ in 0..400 {
        spin();
    }
    println!("snd-test: OK (440 Hz 200 ms + 660 Hz 200 ms)");
}
