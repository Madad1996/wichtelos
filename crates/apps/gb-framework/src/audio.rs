//! Game Boy audio worker: drains the SPSC ring, writes 1024-frame periods to
//! `/dev/snd` and feeds the optional WAV dump.
//!
//! The emulator thread only pushes PCM into [`rkos_app::SpscRing`]; every
//! audio syscall (device write, FAT dump slice) happens here. Waiting for data
//! uses `nanosleep`, never a spin loop, because the rkos scheduler is
//! cooperative.

use alloc::sync::Arc;
use core::sync::atomic::{AtomicU64, Ordering};

use rkos_app::spsc::SpscRing;
use rkos_app::thread::{self, JoinHandle};
use rkos_log::logln;

use crate::pcm::{SndOut, WavDump};

/// SPSC ring capacity in `i16` values (8 KiB, 2048 stereo frames).
pub const RING_I16: usize = 4096;
/// Virtio-snd period: 1024 stereo frames (4096 bytes).
pub const PERIOD_FRAMES: usize = 1024;
/// Worker stack; the sink and the period buffer fit comfortably.
pub const STACK_BYTES: usize = 64 * 1024;

/// Emulator frame counter, updated by the frame thread and reported by the
/// audio thread so the frame callback itself performs no syscall/log write.
pub struct FrameClock {
    frames: AtomicU64,
    start_ms: AtomicU64,
}

impl FrameClock {
    pub const fn new() -> Self {
        Self {
            frames: AtomicU64::new(0),
            start_ms: AtomicU64::new(0),
        }
    }

    /// Count one rendered emulator frame (called from the frame callback).
    pub fn tick(&self) {
        if self.start_ms.load(Ordering::Relaxed) == 0 {
            self.start_ms
                .store(thread::now_ms().max(1), Ordering::Relaxed);
        }
        self.frames.fetch_add(1, Ordering::Relaxed);
    }

    /// Average frames per second since the first frame.
    pub fn fps(&self, now_ms: u64) -> u64 {
        let start = self.start_ms.load(Ordering::Relaxed);
        let frames = self.frames.load(Ordering::Relaxed);
        if start == 0 || now_ms <= start {
            0
        } else {
            frames.saturating_mul(1000) / (now_ms - start)
        }
    }
}

/// Spawn the audio worker with the producer side of `ring`.
pub fn start(
    ring: Arc<SpscRing<RING_I16>>,
    dump: Option<WavDump>,
    clock: Arc<FrameClock>,
) -> Option<JoinHandle> {
    thread::spawn("gb-audio", STACK_BYTES, move || run(ring, dump, clock))
}

fn run(ring: Arc<SpscRing<RING_I16>>, mut dump: Option<WavDump>, clock: Arc<FrameClock>) {
    let tid = thread::current_tid();
    logln!("gb: audio thread started tid={tid}");
    let mut out = SndOut::new();
    if out.is_none() {
        logln!("gb: /dev/snd nicht verfuegbar, Audio stumm");
    }
    let mut period = [0i16; PERIOD_FRAMES * 2];
    let mut last_log = thread::now_ms();
    loop {
        if ring.available_frames() < PERIOD_FRAMES {
            // Not enough for a whole period yet. Sleep in the scheduler; the
            // emulator thread (which may be blocked on the compositor) runs.
            thread::sleep_ms(1);
        } else {
            let frames = ring.pop_into(&mut period);
            if frames > 0 {
                let samples = &period[..frames * 2];
                if let Some(dump) = dump.as_mut() {
                    dump.append(samples);
                }
                if let Some(out) = out.as_mut() {
                    write_period(out, samples);
                }
            }
        }
        // Drain the (already full) WAV buffer in 63 KiB slices. This costs
        // nothing in the emulator frame and finishes within a few periods.
        if let Some(dump) = dump.as_mut() {
            dump.pump();
        }
        let now = thread::now_ms();
        if now.saturating_sub(last_log) >= 1000 {
            last_log = now;
            let frames = out.as_ref().map_or(0, SndOut::frames);
            logln!(
                "gb: fps={} pcm frames={} dropped={} buffered={}",
                clock.fps(now),
                frames,
                ring.dropped_frames(),
                ring.available_frames()
            );
        }
    }
}

/// Write one period, sleeping on `EAGAIN` instead of blocking in the kernel.
///
/// If the device stays busy for ~200 ms the period is dropped; the ring's
/// producer policy already counts real overflow, and retrying forever would
/// stall the WAV dump behind a stuck device.
fn write_period(out: &mut SndOut, samples: &[i16]) {
    let mut attempts = 0u32;
    loop {
        match out.write_period(samples) {
            Ok(_) => return,
            Err(-11) => {
                // EAGAIN: both virtio-snd slots are in flight.
                thread::sleep_ms(1);
                attempts += 1;
                if attempts > 200 {
                    return;
                }
            }
            Err(errno) => {
                out.note_error(errno);
                out.reopen();
                thread::sleep_ms(5);
                attempts += 1;
                if attempts > 20 {
                    return;
                }
            }
        }
    }
}
