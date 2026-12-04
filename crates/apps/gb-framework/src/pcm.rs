//! PCM output for the Game Boy process: `/dev/snd` sink plus optional WAV dump.
//!
//! Both paths are non-blocking. The sink keeps an 8 KiB ring (2048 stereo
//! frames, ~42 ms) and hands the kernel at most 1024 frames per `write`; a
//! full ring drops new frames instead of stalling the emulator. The WAV dump
//! buffers the first five seconds and streams them to the FAT data disk, so
//! the sound can be checked on the host without speakers.
//!
//! syscalls: `openat`, `write`, `ioctl`, `close` (aarch64 Linux ABI).
//!
//! QEMU (aarch64 `virt`, virtio-mmio — the kernel driver probes mmio, so
//! `virtio-sound-pci` is not the working option here):
//!
//! ```text
//! -audiodev wav,id=snd,path=build/gb-audio/qemu.wav \
//! -device virtio-sound-device,audiodev=snd,streams=1
//! ```
//!
//! The same device works with `-audiodev none`; `scripts/audio-test.sh` uses
//! both the device and the WAV backend for the upstream /dev/snd test.

use alloc::vec::Vec;
use core::arch::asm;

use rkos_linux_abi::abi::NR;
use rkos_log::logln;

/// Interleaved stereo S16 frames.
const CHANNELS: usize = 2;
/// Bytes of one stereo S16 frame.
const FRAME_BYTES: usize = CHANNELS * 2;

const RKIO_SND_INFO: u64 = 0x524b_2001;
const RKSND_FORMAT_S16_LE: u16 = 0;

const O_WRONLY: u64 = 1;
const O_CREAT: u64 = 0o100;
const O_TRUNC: u64 = 0o1000;

/// Seconds the WAV dump captures.
const DUMP_SECONDS: u32 = 5;
const DUMP_RATE: u32 = 48_000;
/// PCM bytes in the dump (5 s * 48000 frames * 4 bytes).
const DUMP_BYTES: u32 = DUMP_SECONDS * DUMP_RATE * FRAME_BYTES as u32;

unsafe fn syscall1(nr: u64, a0: u64) -> i64 {
    let ret: i64;
    unsafe {
        asm!("svc #0", in("x8") nr, inlateout("x0") a0 => ret, options(nostack));
    }
    ret
}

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

fn open(path: &str, flags: u64, mode: u64) -> Option<i32> {
    let mut buffer = [0u8; 256];
    if path.len() + 1 > buffer.len() {
        return None;
    }
    buffer[..path.len()].copy_from_slice(path.as_bytes());
    buffer[path.len()] = 0;
    let ret = unsafe {
        syscall4(
            NR::openat,
            (-100i64) as u64,
            buffer.as_ptr() as u64,
            flags,
            mode,
        )
    };
    (ret >= 0).then_some(ret as i32)
}

fn close(fd: i32) {
    let _ = unsafe { syscall1(NR::close, fd as u64) };
}

/// Write all bytes; returns `false` on a short/failed write.
fn write_all(fd: i32, bytes: &[u8]) -> bool {
    let mut offset = 0usize;
    while offset < bytes.len() {
        let ret = unsafe {
            syscall3(
                NR::write,
                fd as u64,
                bytes.as_ptr().add(offset) as u64,
                (bytes.len() - offset) as u64,
            )
        };
        if ret <= 0 {
            return false;
        }
        offset += ret as usize;
    }
    true
}

fn as_bytes(samples: &[i16]) -> &[u8] {
    // SAFETY: `i16` is plain data and aarch64 is little-endian, exactly the
    // S16-LE format the kernel expects.
    unsafe { core::slice::from_raw_parts(samples.as_ptr().cast(), samples.len() * 2) }
}

/// `/dev/snd` playback of fixed 1024-frame periods.
///
/// The audio thread owns this writer; the emulator thread never touches it.
/// A busy virtio queue (`EAGAIN`, -11) is reported to the caller so it can
/// sleep and retry instead of blocking the whole process in the kernel.
pub struct SndOut {
    fd: i32,
    /// Frames accepted by the kernel.
    frames: u64,
    /// First write error is logged once.
    error_logged: bool,
}

impl SndOut {
    /// Open `/dev/snd` and verify the PCM format once.
    pub fn new() -> Option<Self> {
        let fd = open("/dev/snd", O_WRONLY, 0)?;
        let mut info = [0u8; 16];
        let ret = unsafe { syscall3(NR::ioctl, fd as u64, RKIO_SND_INFO, info.as_mut_ptr() as u64) };
        if ret < 0 {
            logln!("gb: /dev/snd ioctl INFO fehlgeschlagen (rc={ret})");
        } else {
            let rate = u32::from_le_bytes([info[0], info[1], info[2], info[3]]);
            let channels = u16::from_le_bytes([info[4], info[5]]);
            let format = u16::from_le_bytes([info[6], info[7]]);
            if rate != DUMP_RATE || channels as usize != CHANNELS || format != RKSND_FORMAT_S16_LE {
                logln!(
                    "gb: /dev/snd Format unerwartet ({} Hz, {} ch, fmt {}), spiele trotzdem",
                    rate,
                    channels,
                    format
                );
            } else {
                logln!("gb: /dev/snd bereit (48000 Hz stereo S16)");
            }
        }
        Some(Self {
            fd,
            frames: 0,
            error_logged: false,
        })
    }

    /// Frames accepted by the kernel so far.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Write one period (interleaved stereo) to `/dev/snd`.
    ///
    /// Returns `Ok(frames)` or the negative errno (`-11` = EAGAIN, both
    /// virtio-snd periods busy).
    pub fn write_period(&mut self, samples: &[i16]) -> Result<usize, i64> {
        let ret = unsafe {
            syscall3(
                NR::write,
                self.fd as u64,
                samples.as_ptr() as u64,
                (samples.len() * 2) as u64,
            )
        };
        if ret > 0 {
            let frames = ret as usize / FRAME_BYTES;
            self.frames = self.frames.wrapping_add(frames as u64);
            Ok(frames)
        } else {
            Err(ret)
        }
    }

    /// Re-open `/dev/snd` after the kernel dropped the device open state
    /// (another app process was spawned). Keeps the old descriptor on failure.
    pub fn reopen(&mut self) {
        if let Some(fd) = open("/dev/snd", O_WRONLY, 0) {
            self.fd = fd;
            logln!("gb: /dev/snd neu geoeffnet");
        }
    }

    /// Log the first hard write error once (EAGAIN is normal and not logged).
    pub fn note_error(&mut self, errno: i64) {
        if !self.error_logged {
            logln!("gb: /dev/snd write errno {}", -errno);
            self.error_logged = true;
        }
    }
}

impl Drop for SndOut {
    fn drop(&mut self) {
        close(self.fd);
    }
}

/// WAV writer (16-bit, 48 kHz, stereo) for the first [`DUMP_SECONDS`].
///
/// The PCM is buffered in the app heap and streamed to the FAT data disk in
/// 63 KiB slices once the five seconds are complete. Writing every frame was
/// both slow (one cluster update per frame) and fragile: the FAT write path
/// sets the directory entry size to the end of each write, so a later short
/// header update at offset 0 would shrink the file back to 44 bytes.
pub struct WavDump {
    fd: i32,
    pcm: Vec<u8>,
    /// PCM bytes already handed to the FAT module.
    written: usize,
    finished: bool,
}

/// Bytes written per frame while draining the dump buffer (63 KiB).
const DUMP_CHUNK: usize = 63 * 1024;

impl WavDump {
    /// Create the file and write the WAV header on the emulator thread, before
    /// the audio worker starts. Only PCM slices are written from the worker.
    pub fn create(path: &str) -> Option<Self> {
        let fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0o644)?;
        let header = wav_header(DUMP_BYTES);
        if !write_all(fd, &header) {
            logln!("gb: audio dump Header nicht schreibbar");
            close(fd);
            return None;
        }
        logln!(
            "gb: audio dump -> {} ({} s, {} B PCM)",
            path,
            DUMP_SECONDS,
            DUMP_BYTES
        );
        Some(Self {
            fd,
            pcm: Vec::with_capacity(DUMP_BYTES as usize),
            written: 0,
            finished: false,
        })
    }

    /// Append interleaved stereo samples until the dump is full.
    pub fn append(&mut self, samples: &[i16]) {
        if self.finished || self.pcm.len() >= DUMP_BYTES as usize {
            return;
        }
        let remaining = DUMP_BYTES as usize - self.pcm.len();
        let bytes = as_bytes(samples);
        let take = bytes.len().min(remaining) & !(FRAME_BYTES - 1);
        self.pcm.extend_from_slice(&bytes[..take]);
    }

    /// Stream a slice of the completed buffer to `/disk` (called once per
    /// audio period, so the FAT cluster write never stalls the emulator).
    pub fn pump(&mut self) {
        if self.finished || self.pcm.len() < DUMP_BYTES as usize {
            return;
        }
        let end = (self.written + DUMP_CHUNK).min(self.pcm.len());
        if end > self.written {
            if !write_all(self.fd, &self.pcm[self.written..end]) {
                logln!("gb: audio dump Schreibfehler bei {} B", self.written);
                close(self.fd);
                self.finished = true;
                return;
            }
            self.written = end;
        }
        if self.written >= self.pcm.len() {
            close(self.fd);
            self.finished = true;
            logln!(
                "gb: audio dump fertig ({} B, {} s)",
                self.written + 44,
                self.written / (DUMP_RATE as usize * FRAME_BYTES)
            );
        }
    }
}

fn wav_header(data: u32) -> [u8; 44] {
    let mut header = [0u8; 44];
    header[0..4].copy_from_slice(b"RIFF");
    header[4..8].copy_from_slice(&(36 + data).to_le_bytes());
    header[8..12].copy_from_slice(b"WAVE");
    header[12..16].copy_from_slice(b"fmt ");
    header[16..20].copy_from_slice(&16u32.to_le_bytes());
    header[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    header[22..24].copy_from_slice(&(CHANNELS as u16).to_le_bytes());
    header[24..28].copy_from_slice(&DUMP_RATE.to_le_bytes());
    header[28..32].copy_from_slice(&(DUMP_RATE * FRAME_BYTES as u32).to_le_bytes());
    header[32..34].copy_from_slice(&(FRAME_BYTES as u16).to_le_bytes());
    header[34..36].copy_from_slice(&16u16.to_le_bytes()); // bits/sample
    header[36..40].copy_from_slice(b"data");
    header[40..44].copy_from_slice(&data.to_le_bytes());
    header
}
