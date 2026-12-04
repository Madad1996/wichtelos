//! Single-producer/single-consumer PCM ring shared between an app's emulator
//! thread and its audio thread.
//!
//! The producer owns [`SpscRing::push`], the consumer [`SpscRing::pop_into`].
//! Head and tail are published with `Release`/`Acquire`, so the audio thread
//! observes sample writes before the head update and the producer reuses space
//! only after the tail update. Dropping frames when the ring is full is the
//! backpressure policy: the producer never blocks and never allocates.
//!
//! `N` is the capacity in `i16` values (must be even, one stereo frame is two
//! values). The type is `Sync`; the single-producer/single-consumer rule is a
//! usage contract, checked by host tests.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// Lock-free SPSC ring of interleaved stereo `i16` samples.
pub struct SpscRing<const N: usize> {
    slots: [UnsafeCell<i16>; N],
    /// Next write position; advanced by the producer only.
    head: AtomicUsize,
    /// Next read position; advanced by the consumer only.
    tail: AtomicUsize,
    /// Frames dropped because the ring was full.
    dropped: AtomicU64,
    /// Frames popped by the consumer.
    consumed: AtomicU64,
}

// SAFETY: the producer writes only slots at `head..` and the consumer reads
// only slots at `tail..head`; the atomics order those accesses. Callers must
// use exactly one producer and one consumer (documented above).
unsafe impl<const N: usize> Sync for SpscRing<N> {}

impl<const N: usize> Default for SpscRing<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> SpscRing<N> {
    /// Create an empty ring. `N` must be even.
    pub const fn new() -> Self {
        assert!(N % 2 == 0, "SpscRing capacity must be even");
        Self {
            slots: [const { UnsafeCell::new(0) }; N],
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            dropped: AtomicU64::new(0),
            consumed: AtomicU64::new(0),
        }
    }

    /// Capacity in stereo frames.
    pub const fn capacity_frames(&self) -> usize {
        N / 2
    }

    /// Frames currently buffered.
    pub fn available_frames(&self) -> usize {
        let head = self.head.load(Ordering::Acquire);
        let tail = self.tail.load(Ordering::Acquire);
        head.wrapping_sub(tail) / 2
    }

    /// Frames that can be pushed without dropping any.
    pub fn free_frames(&self) -> usize {
        self.capacity_frames().saturating_sub(self.available_frames())
    }

    /// Append interleaved stereo samples; returns the number of frames queued.
    ///
    /// Frames that do not fit are dropped (and counted). The slice length is
    /// rounded down to whole frames.
    pub fn push(&self, samples: &[i16]) -> usize {
        let frames = samples.len() / 2;
        if frames == 0 {
            return 0;
        }
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        let used = head.wrapping_sub(tail);
        let free = N.saturating_sub(used) / 2;
        let accepted = frames.min(free);
        for index in 0..accepted * 2 {
            let slot = (head + index) % N;
            // SAFETY: the producer owns slots `head..head + accepted*2`, and
            // the consumer cannot reach them before the Release head store.
            unsafe {
                *self.slots[slot].get() = samples[index];
            }
        }
        self.head
            .store(head.wrapping_add(accepted * 2), Ordering::Release);
        if accepted < frames {
            self.dropped
                .fetch_add((frames - accepted) as u64, Ordering::Relaxed);
        }
        accepted
    }

    /// Pop up to `out.len()/2` frames; returns the number of frames read.
    ///
    /// The caller must not read the same ring concurrently (single consumer).
    pub fn pop_into(&self, out: &mut [i16]) -> usize {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        let available = head.wrapping_sub(tail) / 2;
        let frames = available.min(out.len() / 2);
        for index in 0..frames * 2 {
            let slot = (tail + index) % N;
            // SAFETY: the consumer owns slots `tail..tail + frames*2`; the
            // producer only reuses them after the Release tail store below.
            out[index] = unsafe { *self.slots[slot].get() };
        }
        self.tail
            .store(tail.wrapping_add(frames * 2), Ordering::Release);
        self.consumed.fetch_add(frames as u64, Ordering::Relaxed);
        frames
    }

    /// Frames dropped on the producer side (ring full).
    pub fn dropped_frames(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Frames the consumer has popped.
    pub fn consumed_frames(&self) -> u64 {
        self.consumed.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::sync::Arc;

    #[test]
    fn fifo_and_wrap() {
        let ring: SpscRing<16> = SpscRing::new();
        let input: [i16; 12] = [1, -1, 2, -2, 3, -3, 4, -4, 5, -5, 6, -6];
        assert_eq!(ring.push(&input), 6);
        let mut out = [0i16; 8];
        assert_eq!(ring.pop_into(&mut out), 4);
        assert_eq!(&out[..8], &[1, -1, 2, -2, 3, -3, 4, -4]);
        // Wrap: two more frames, then a 4-frame read crosses the end.
        assert_eq!(ring.push(&[7, -7, 8, -8]), 2);
        let mut out = [0i16; 4];
        assert_eq!(ring.pop_into(&mut out), 2);
        assert_eq!(out, [5, -5, 6, -6]);
        let mut out = [0i16; 4];
        assert_eq!(ring.pop_into(&mut out), 2);
        assert_eq!(out, [7, -7, 8, -8]);
        assert_eq!(ring.available_frames(), 0);
        assert_eq!(ring.consumed_frames(), 8);
    }

    #[test]
    fn full_ring_drops_frames_and_counts_them() {
        let ring: SpscRing<16> = SpscRing::new();
        assert_eq!(ring.push(&[1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6]), 6);
        assert_eq!(ring.available_frames(), 6);
        // Four more frames, only two fit (capacity is eight frames).
        assert_eq!(ring.push(&[7, 7, 8, 8, 9, 9, 10, 10]), 2);
        assert_eq!(ring.dropped_frames(), 2);
        let mut out = [0i16; 12];
        assert_eq!(ring.pop_into(&mut out), 6);
        assert_eq!(&out[..12], &[1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6]);
        assert_eq!(ring.pop_into(&mut out), 2);
        assert_eq!(&out[..4], &[7, 7, 8, 8]);
    }

    #[test]
    fn odd_sample_count_keeps_whole_frames() {
        let ring: SpscRing<8> = SpscRing::new();
        assert_eq!(ring.push(&[1, 2, 3]), 1);
        let mut out = [0i16; 2];
        assert_eq!(ring.pop_into(&mut out), 1);
        assert_eq!(out, [1, 2]);
    }

    #[test]
    fn concurrent_producer_consumer_stays_consistent() {
        const FRAMES: usize = 50_000;
        let ring: Arc<SpscRing<64>> = Arc::new(SpscRing::new());
        let producer_ring = Arc::clone(&ring);
        let producer = std::thread::spawn(move || {
            let mut produced = 0usize;
            while produced < FRAMES {
                let frame = produced as i16;
                produced += producer_ring.push(&[frame, frame]);
            }
            produced
        });
        let mut received = 0usize;
        let mut next = 0i16;
        let mut buffer = [0i16; 32];
        while received < FRAMES {
            let frames = ring.pop_into(&mut buffer);
            if frames == 0 {
                std::thread::yield_now();
                continue;
            }
            for index in 0..frames {
                assert_eq!(buffer[index * 2], next);
                assert_eq!(buffer[index * 2 + 1], next);
                next = next.wrapping_add(1);
                received += 1;
            }
        }
        assert_eq!(producer.join().unwrap(), FRAMES);
        assert_eq!(received, FRAMES);
        assert_eq!(ring.consumed_frames(), FRAMES as u64);
    }
}
