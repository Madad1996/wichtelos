//! virtio-sound playback driver (DeviceID 25).
//!
//! Uses the shared [`super::virtio_mmio`] transport with two split virtqueues:
//!
//! * **control** (queue 0) for `PCM_INFO` / `SET_PARAMS` / `PREPARE` /
//!   `START` / `STOP` / `RELEASE`,
//! * **tx** (queue 2) for playback: one `virtio_snd_pcm_xfer { stream_id }`
//!   header, the interleaved S16 data and an 8-byte
//!   `virtio_snd_pcm_status { status, latency_bytes }`.
//!
//! One output stream is used. The format is fixed to 48 kHz, stereo, S16
//! (the kernel mixer always produces this), with a 1024-frame period and two
//! periods in flight. Requests are synchronous/polling; the Tx ring is drained
//! from [`VirtioSnd::write_frames`] / [`VirtioSnd::drain`] with a timer
//! deadline.
//!
//! Note: the actual virtio-snd ABI has a 4-byte Tx xfer header (only
//! `stream_id`; the data length is the descriptor length) and an 8-byte status
//! struct - not a separate `data_len` field / one status byte.
//!
//! Test WAV backend: `-audiodev wav,id=snd,path=build/audio.wav
//! -device virtio-sound-device,audiodev=snd`.
use super::virtio_mmio::VirtioMmio;

/// Virtio device id of a sound device.
pub const DEVICE_ID_SOUND: u32 = 25;

/// Control queue.
pub const QUEUE_CONTROL: u16 = 0;
/// Event queue (unused; no events are requested).
pub const QUEUE_EVENT: u16 = 1;
/// Playback queue.
pub const QUEUE_TX: u16 = 2;
/// Capture queue (unused).
pub const QUEUE_RX: u16 = 3;

const R_PCM_INFO: u32 = 0x0100;
const R_PCM_SET_PARAMS: u32 = 0x0101;
const R_PCM_PREPARE: u32 = 0x0102;
const R_PCM_RELEASE: u32 = 0x0103;
const R_PCM_START: u32 = 0x0104;
const R_PCM_STOP: u32 = 0x0105;

const S_OK: u32 = 0x8000;

const FMT_S16: u8 = 5;
const RATE_48000: u8 = 7;
const DIRECTION_OUTPUT: u8 = 0;

/// PCM period: 1024 frames (4096 bytes for stereo S16).
pub const PERIOD_FRAMES: u32 = 1024;
/// PCM period in bytes.
pub const PERIOD_BYTES: u32 = PERIOD_FRAMES * 4;
/// Hardware buffer: two periods.
pub const BUFFER_BYTES: u32 = PERIOD_BYTES * 2;
/// Maximum frames accepted by one `write_frames` call (one period).
pub const MAX_TX_FRAMES: usize = PERIOD_FRAMES as usize;
/// Number of Tx chains that may be in flight.
pub const MAX_IN_FLIGHT: usize = 2;

const CONTROL_TIMEOUT_MS: u64 = 2_000;
const DRAIN_TIMEOUT_MS: u64 = 3_000;
const TIMEOUT_SPINS: u64 = 200_000_000;

/// Errors returned by the sound driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SndError {
    /// No virtio-sound device was found or it could not be configured.
    NoDevice,
    /// The device has no playback (output) stream.
    NoOutputStream,
    /// A control request was rejected by the device (`VIRTIO_SND_S_*` code).
    Control(u32),
    /// The device did not complete a request before the deadline.
    Timeout,
    /// The frame buffer is not stereo S16 or exceeds one period.
    InvalidLength,
    /// No Tx descriptor/chain is free.
    QueueFull,
    /// The device status reported a non-OK PCM status.
    PcmStatus(u32),
    /// A Tx completion reported an unexpected status.
    Io,
}

/// Summary of the configured stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SndInfo {
    pub streams: u32,
    pub jacks: u32,
    pub stream_id: u32,
    pub channels: u8,
    pub rate: u32,
    pub period_bytes: u32,
    pub buffer_bytes: u32,
}

/// A configured virtio-snd playback stream.
pub struct VirtioSnd {
    device: VirtioMmio,
    info: SndInfo,
    volume: u8,
    /// One Tx xfer header per in-flight slot (4 bytes, device reads).
    tx_xfer: [u32; MAX_IN_FLIGHT],
    /// One Tx status per in-flight slot (8 bytes, device writes).
    tx_status: [[u8; 8]; MAX_IN_FLIGHT],
    /// Volume-scaled sample copy per slot; stable until the chain completes.
    tx_data: [[i16; MAX_TX_FRAMES * 2]; MAX_IN_FLIGHT],
    tx_used: [bool; MAX_IN_FLIGHT],
    tx_heads: [u16; MAX_IN_FLIGHT],
    in_flight: usize,
    underruns: u32,
}

impl VirtioSnd {
    /// Find the virtio-sound device, select the first output stream and start
    /// it with 48 kHz stereo S16 / 2x1024-frame periods.
    pub fn init() -> Option<Self> {
        let device = VirtioMmio::find_with_queues(DEVICE_ID_SOUND, &[QUEUE_CONTROL, QUEUE_TX])?;
        let features = device.device_features();
        let jacks = device.config_u32(0).unwrap_or(0);
        let streams = device.config_u32(4).unwrap_or(0);
        if streams == 0 {
            rkos_log::logln!("virtio-snd: no PCM streams, ignoring device");
            return None;
        }
        rkos_log::logln!(
            "virtio-snd: device @ {:#x} ({} mmio), features={:#x}, jacks={}, streams={}",
            device.base(),
            if device.is_legacy() {
                "legacy v1"
            } else {
                "modern v2"
            },
            features,
            jacks,
            streams
        );

        let mut snd = Self {
            device,
            info: SndInfo {
                streams,
                jacks,
                stream_id: 0,
                channels: 2,
                rate: 48_000,
                period_bytes: PERIOD_BYTES,
                buffer_bytes: BUFFER_BYTES,
            },
            volume: 255,
            tx_xfer: [0; MAX_IN_FLIGHT],
            tx_status: [[0; 8]; MAX_IN_FLIGHT],
            tx_data: [[0; MAX_TX_FRAMES * 2]; MAX_IN_FLIGHT],
            tx_used: [false; MAX_IN_FLIGHT],
            tx_heads: [0; MAX_IN_FLIGHT],
            in_flight: 0,
            underruns: 0,
        };

        match snd.find_output_stream(streams) {
            Ok(stream_id) => snd.info.stream_id = stream_id,
            Err(error) => {
                rkos_log::logln!("virtio-snd: no output stream ({error:?})");
                return None;
            }
        }
        if let Err(error) = snd.configure_stream() {
            rkos_log::logln!("virtio-snd: stream setup failed ({error:?})");
            return None;
        }
        rkos_log::logln!(
            "virtio-snd: stream {} output, 48000 Hz stereo S16, period {} bytes, buffer {} bytes",
            snd.info.stream_id,
            snd.info.period_bytes,
            snd.info.buffer_bytes
        );
        Some(snd)
    }

    /// Summary of the configured stream.
    pub fn info(&self) -> SndInfo {
        self.info
    }

    /// Number of dropped/underrun writes (no free Tx slot).
    pub fn underruns(&self) -> u32 {
        self.underruns
    }

    /// Set the software volume applied before the samples enter the Tx queue.
    pub fn set_volume(&mut self, volume: u8) {
        self.volume = volume;
    }

    /// Software volume (0..=255).
    pub fn volume(&self) -> u8 {
        self.volume
    }

    /// `true` when at least one Tx slot is free after polling completions.
    pub fn writable(&mut self) -> bool {
        if self.poll_tx().is_err() {
            return false;
        }
        self.tx_used.iter().any(|used| !*used)
    }

    /// Write interleaved stereo S16 frames (48 kHz).
    ///
    /// Returns the number of frames accepted. `Ok(0)` means both Tx slots are
    /// still in flight (the caller may retry); `underruns` is incremented in
    /// that case. A frame buffer longer than one period is rejected.
    pub fn write_frames(&mut self, frames: &[i16]) -> Result<usize, SndError> {
        if frames.len() % 2 != 0 {
            return Err(SndError::InvalidLength);
        }
        let frame_count = frames.len() / 2;
        if frame_count == 0 {
            return Ok(0);
        }
        if frame_count > MAX_TX_FRAMES {
            return Err(SndError::InvalidLength);
        }

        self.poll_tx()?;
        let slot = match self.tx_used.iter().position(|used| !*used) {
            Some(slot) => slot,
            None => {
                self.underruns = self.underruns.wrapping_add(1);
                return Ok(0);
            }
        };

        for (index, sample) in frames.iter().enumerate() {
            let scaled = (*sample as i32 * self.volume as i32) / 255;
            self.tx_data[slot][index] = scaled.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        }
        self.tx_xfer[slot] = self.info.stream_id;
        self.tx_status[slot] = [0; 8];

        let chain = [
            (
                core::ptr::addr_of!(self.tx_xfer[slot]) as u64,
                core::mem::size_of::<u32>() as u32,
                false,
            ),
            (
                core::ptr::addr_of!(self.tx_data[slot]) as u64,
                (frames.len() * core::mem::size_of::<i16>()) as u32,
                false,
            ),
            (
                core::ptr::addr_of!(self.tx_status[slot]) as u64,
                self.tx_status[slot].len() as u32,
                true,
            ),
        ];
        let head = self
            .device
            .queue_add_chain_on(QUEUE_TX, &chain)
            .ok_or(SndError::QueueFull)?;
        self.tx_heads[slot] = head;
        self.tx_used[slot] = true;
        self.in_flight += 1;
        Ok(frame_count)
    }

    /// Wait until every queued Tx chain has completed.
    pub fn drain(&mut self) -> Result<(), SndError> {
        let has_timer = rkos_arch::timer::freq_hz() != 0;
        let deadline = rkos_arch::timer::now_ms().saturating_add(DRAIN_TIMEOUT_MS);
        let mut spins = 0u64;
        while self.in_flight > 0 {
            self.poll_tx()?;
            if self.in_flight == 0 {
                return Ok(());
            }
            if has_timer {
                if rkos_arch::timer::now_ms() >= deadline {
                    return Err(SndError::Timeout);
                }
            } else if spins >= TIMEOUT_SPINS {
                return Err(SndError::Timeout);
            }
            spins = spins.wrapping_add(1);
            core::hint::spin_loop();
        }
        Ok(())
    }

    /// Stop and release the playback stream (best effort).
    ///
    /// Not required for normal playback; used when a caller wants to leave the
    /// device quiescent before shutting down.
    pub fn stop(&mut self) -> Result<(), SndError> {
        let mut response = [0u8; 4];
        self.control(&pcm_header(R_PCM_STOP, self.info.stream_id), &mut response)?;
        self.control(
            &pcm_header(R_PCM_RELEASE, self.info.stream_id),
            &mut response,
        )?;
        Ok(())
    }

    /// Poll completed Tx chains and validate the PCM status.
    fn poll_tx(&mut self) -> Result<(), SndError> {
        loop {
            let Some((head, _used_len)) = self.device.queue_used_pop_chain_on(QUEUE_TX) else {
                break;
            };
            let mut matched = None;
            for slot in 0..MAX_IN_FLIGHT {
                if self.tx_used[slot] && self.tx_heads[slot] == head {
                    matched = Some(slot);
                    break;
                }
            }
            let Some(slot) = matched else {
                continue;
            };
            let status = u32::from_le_bytes([
                self.tx_status[slot][0],
                self.tx_status[slot][1],
                self.tx_status[slot][2],
                self.tx_status[slot][3],
            ]);
            self.tx_used[slot] = false;
            self.in_flight = self.in_flight.saturating_sub(1);
            if status != S_OK {
                return Err(SndError::PcmStatus(status));
            }
        }
        Ok(())
    }

    fn find_output_stream(&mut self, streams: u32) -> Result<u32, SndError> {
        const PCM_INFO_SIZE: usize = 32;
        let count = streams.min(8);
        let mut request = [0u8; 16];
        put_u32(&mut request, 0, R_PCM_INFO);
        put_u32(&mut request, 4, 0); // start_id
        put_u32(&mut request, 8, count);
        put_u32(&mut request, 12, PCM_INFO_SIZE as u32);
        let mut response = [0u8; 4 + 8 * PCM_INFO_SIZE];
        self.control(&request, &mut response)?;
        for index in 0..count as usize {
            let base = 4 + index * PCM_INFO_SIZE;
            // virtio_snd_info (4) + features (4) + formats (8) + rates (8),
            // then the direction byte.
            if response[base + 24] == DIRECTION_OUTPUT {
                return Ok(index as u32);
            }
        }
        Err(SndError::NoOutputStream)
    }

    fn configure_stream(&mut self) -> Result<(), SndError> {
        // SET_PARAMS: code, stream_id, buffer_bytes, period_bytes, features,
        // channels, format, rate, padding.
        let mut request = [0u8; 24];
        put_u32(&mut request, 0, R_PCM_SET_PARAMS);
        put_u32(&mut request, 4, self.info.stream_id);
        put_u32(&mut request, 8, BUFFER_BYTES);
        put_u32(&mut request, 12, PERIOD_BYTES);
        put_u32(&mut request, 16, 0); // features
        request[20] = 2; // channels
        request[21] = FMT_S16;
        request[22] = RATE_48000;
        request[23] = 0;
        let mut response = [0u8; 4];
        self.control(&request, &mut response)?;
        self.control(
            &pcm_header(R_PCM_PREPARE, self.info.stream_id),
            &mut response,
        )?;
        self.control(&pcm_header(R_PCM_START, self.info.stream_id), &mut response)?;
        Ok(())
    }

    fn control(&mut self, request: &[u8], response: &mut [u8]) -> Result<(), SndError> {
        if request.is_empty() || response.len() < 4 {
            return Err(SndError::InvalidLength);
        }
        let chain = [
            (request.as_ptr() as u64, request.len() as u32, false),
            (response.as_mut_ptr() as u64, response.len() as u32, true),
        ];
        let head = self
            .device
            .queue_add_chain_on(QUEUE_CONTROL, &chain)
            .ok_or(SndError::QueueFull)?;

        let has_timer = rkos_arch::timer::freq_hz() != 0;
        let deadline = rkos_arch::timer::now_ms().saturating_add(CONTROL_TIMEOUT_MS);
        let mut spins = 0u64;
        loop {
            if let Some((id, _used_len)) = self.device.queue_used_pop_chain_on(QUEUE_CONTROL) {
                if id == head {
                    break;
                }
            }
            if has_timer {
                if rkos_arch::timer::now_ms() >= deadline {
                    return Err(SndError::Timeout);
                }
            } else if spins >= TIMEOUT_SPINS {
                return Err(SndError::Timeout);
            }
            spins = spins.wrapping_add(1);
            core::hint::spin_loop();
        }

        let code = u32::from_le_bytes([response[0], response[1], response[2], response[3]]);
        if code == S_OK {
            Ok(())
        } else {
            Err(SndError::Control(code))
        }
    }
}

fn pcm_header(code: u32, stream_id: u32) -> [u8; 8] {
    let mut request = [0u8; 8];
    put_u32(&mut request, 0, code);
    put_u32(&mut request, 4, stream_id);
    request
}

fn put_u32(buffer: &mut [u8], offset: usize, value: u32) {
    buffer[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}
