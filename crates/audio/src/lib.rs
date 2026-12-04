//! `rkos-audio` - a tiny no_std software mixer for system sounds.
//!
//! Four voices, three waveforms (sine/square/triangle), an ADSR envelope and a
//! fixed set of UI sounds. Output is interleaved 48 kHz stereo `i16`, exactly
//! what the virtio-snd driver expects. All math is integer/fixed-point; the
//! mixer clamps instead of wrapping, so a mix of four loud voices can never
//! produce a sign flip.
//!
//! The crate is platform independent and has host tests (`cargo test` in
//! `crates/audio`); the kernel links it as `rkos-audio`.
#![cfg_attr(not(test), no_std)]

/// Output sample rate in Hz.
pub const SAMPLE_RATE: u32 = 48_000;
/// Output channels (interleaved stereo).
pub const CHANNELS: usize = 2;
/// Number of mixer voices.
pub const VOICES: usize = 4;
/// Maximum tones in one `Sound` sequence.
const MAX_TONES: usize = 4;

/// Peak amplitude of one voice before summing. Four voices intentionally
/// exceed the `i16` range and are clamped by the mixer.
const PER_VOICE_PEAK: i64 = 20_000;
/// Attack time in milliseconds.
const ATTACK_MS: u32 = 5;
/// Decay time in milliseconds.
const DECAY_MS: u32 = 15;
/// Sustain level in percent.
const SUSTAIN_PERCENT: i64 = 75;
/// Release time in milliseconds at the end of a sound.
const RELEASE_MS: u32 = 30;

/// One cycle of a sine wave, 64 entries, scaled to `i16` range.
const SINE: [i16; 64] = [
    0, 3212, 6393, 9512, 12539, 15446, 18204, 20787, 23170, 25329, 27245, 28898, 30273, 31356,
    32137, 32609, 32767, 32609, 32137, 31356, 30273, 28898, 27245, 25329, 23170, 20787, 18204,
    15446, 12539, 9512, 6393, 3212, 0, -3212, -6393, -9512, -12539, -15446, -18204, -20787, -23170,
    -25329, -27245, -28898, -30273, -31356, -32137, -32609, -32767, -32609, -32137, -31356, -30273,
    -28898, -27245, -25329, -23170, -20787, -18204, -15446, -12539, -9512, -6393, -3212,
];

/// Oscillator waveform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Waveform {
    Sine,
    Square,
    Triangle,
}

/// One tone inside a [`Sound`] sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tone {
    /// Frequency in Hz.
    pub freq_hz: u16,
    /// Duration in milliseconds.
    pub ms: u16,
    /// Oscillator waveform.
    pub waveform: Waveform,
}

/// A fixed UI sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sound {
    /// Startup chime.
    Boot,
    /// Short click for launcher/taskbar/window actions.
    Click,
    /// Error beep (app load failure).
    Error,
    /// Notification.
    Notify,
    /// Success.
    Ok,
}

impl Sound {
    /// Tone sequence of this sound.
    pub const fn tones(self) -> &'static [Tone] {
        const BOOT: [Tone; 3] = [
            Tone {
                freq_hz: 523,
                ms: 100,
                waveform: Waveform::Sine,
            },
            Tone {
                freq_hz: 659,
                ms: 100,
                waveform: Waveform::Sine,
            },
            Tone {
                freq_hz: 784,
                ms: 160,
                waveform: Waveform::Sine,
            },
        ];
        const CLICK: [Tone; 1] = [Tone {
            freq_hz: 1400,
            ms: 12,
            waveform: Waveform::Square,
        }];
        const ERROR: [Tone; 2] = [
            Tone {
                freq_hz: 220,
                ms: 140,
                waveform: Waveform::Square,
            },
            Tone {
                freq_hz: 165,
                ms: 180,
                waveform: Waveform::Square,
            },
        ];
        const NOTIFY: [Tone; 2] = [
            Tone {
                freq_hz: 880,
                ms: 70,
                waveform: Waveform::Sine,
            },
            Tone {
                freq_hz: 1175,
                ms: 90,
                waveform: Waveform::Sine,
            },
        ];
        const OK: [Tone; 2] = [
            Tone {
                freq_hz: 660,
                ms: 70,
                waveform: Waveform::Sine,
            },
            Tone {
                freq_hz: 880,
                ms: 110,
                waveform: Waveform::Sine,
            },
        ];
        match self {
            Self::Boot => &BOOT,
            Self::Click => &CLICK,
            Self::Error => &ERROR,
            Self::Notify => &NOTIFY,
            Self::Ok => &OK,
        }
    }
}

#[derive(Clone, Copy)]
struct Voice {
    active: bool,
    tones: [Tone; MAX_TONES],
    tone_count: u8,
    tone_index: u8,
    tone_frame: u32,
    frame: u32,
    total_frames: u32,
    phase: u32,
    age: u64,
}

impl Voice {
    const fn idle() -> Self {
        Self {
            active: false,
            tones: [Tone {
                freq_hz: 0,
                ms: 0,
                waveform: Waveform::Sine,
            }; MAX_TONES],
            tone_count: 0,
            tone_index: 0,
            tone_frame: 0,
            frame: 0,
            total_frames: 0,
            phase: 0,
            age: 0,
        }
    }
}

/// Convert milliseconds to 48 kHz frames.
#[inline]
pub fn ms_to_frames(ms: u32) -> u32 {
    ((ms as u64 * SAMPLE_RATE as u64) / 1000) as u32
}

/// The software mixer.
pub struct Audio {
    voices: [Voice; VOICES],
    volume: u8,
    next_age: u64,
}

impl Audio {
    /// Create a silent mixer at full volume.
    pub const fn new() -> Self {
        Self {
            voices: [Voice::idle(); VOICES],
            volume: 255,
            next_age: 0,
        }
    }

    /// Set the master volume (0 = mute, 255 = full).
    pub fn set_volume(&mut self, volume: u8) {
        self.volume = volume;
    }

    /// Master volume.
    pub fn volume(&self) -> u8 {
        self.volume
    }

    /// Start a fixed UI sound. Reuses the oldest voice when all are busy.
    pub fn play(&mut self, sound: Sound) -> bool {
        self.play_tones(sound.tones())
    }

    /// Play one custom tone (diagnostics / the `sound-selftest` feature).
    pub fn play_tone(&mut self, freq_hz: u16, ms: u16) -> bool {
        self.play_tones(&[Tone {
            freq_hz,
            ms,
            waveform: Waveform::Sine,
        }])
    }

    /// `true` while at least one voice is producing sound.
    pub fn active(&self) -> bool {
        self.voices.iter().any(|voice| voice.active)
    }

    fn play_tones(&mut self, tones: &[Tone]) -> bool {
        let count = tones.len().min(MAX_TONES);
        if count == 0 || self.volume == 0 {
            return false;
        }
        let index = self
            .voices
            .iter()
            .position(|voice| !voice.active)
            .unwrap_or_else(|| {
                self.voices
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, voice)| voice.age)
                    .map(|(index, _)| index)
                    .unwrap_or(0)
            });
        let mut voice = Voice::idle();
        voice.active = true;
        voice.tones[..count].copy_from_slice(&tones[..count]);
        voice.tone_count = count as u8;
        voice.total_frames = tones[..count]
            .iter()
            .map(|tone| ms_to_frames(tone.ms as u32))
            .sum();
        voice.age = self.next_age;
        self.next_age = self.next_age.wrapping_add(1);
        self.voices[index] = voice;
        true
    }

    /// Fill `out` with interleaved stereo samples, mixing all active voices.
    ///
    /// An odd-length buffer leaves the final `i16` at zero; an empty buffer is
    /// a no-op. Samples are clamped to the `i16` range.
    pub fn mix_into(&mut self, out: &mut [i16]) {
        for sample in out.iter_mut() {
            *sample = 0;
        }
        let frames = out.len() / CHANNELS;
        for frame in 0..frames {
            let mut mixed: i64 = 0;
            for voice in self.voices.iter_mut() {
                if !voice.active {
                    continue;
                }
                if voice.frame >= voice.total_frames {
                    voice.active = false;
                    continue;
                }
                let mut tone = voice.tones[voice.tone_index as usize];
                let tone_frames = ms_to_frames(tone.ms as u32);
                if voice.tone_frame >= tone_frames {
                    voice.tone_index = voice.tone_index.saturating_add(1);
                    voice.tone_frame = 0;
                    if voice.tone_index >= voice.tone_count {
                        voice.active = false;
                        continue;
                    }
                    tone = voice.tones[voice.tone_index as usize];
                }

                let oscillator = match tone.waveform {
                    Waveform::Sine => SINE[((voice.phase >> 26) & 63) as usize] as i64,
                    Waveform::Square => {
                        if voice.phase & 0x8000_0000 != 0 {
                            -32767
                        } else {
                            32767
                        }
                    }
                    Waveform::Triangle => {
                        let p = ((voice.phase >> 16) & 0xffff) as i64;
                        if p < 0x8000 {
                            p * 2 - 32768
                        } else {
                            98303 - p * 2
                        }
                    }
                };
                let envelope = envelope(voice.frame, voice.total_frames);
                mixed += oscillator * envelope * self.volume as i64 * PER_VOICE_PEAK
                    / (100 * 255 * 32767);
                voice.phase = voice
                    .phase
                    .wrapping_add(phase_increment(tone.freq_hz as u32));
                voice.tone_frame = voice.tone_frame.saturating_add(1);
                voice.frame = voice.frame.saturating_add(1);
            }
            let sample = mixed.clamp(i16::MIN as i64, i16::MAX as i64) as i16;
            out[frame * CHANNELS] = sample;
            out[frame * CHANNELS + 1] = sample;
        }
    }
}

impl Default for Audio {
    fn default() -> Self {
        Self::new()
    }
}

#[inline]
fn phase_increment(freq_hz: u32) -> u32 {
    // 32-bit phase: 2^32 = one cycle.
    ((freq_hz as u64 * (1u64 << 32)) / SAMPLE_RATE as u64) as u32
}

#[inline]
fn envelope(frame: u32, total: u32) -> i64 {
    if total == 0 {
        return 0;
    }
    let attack = ms_to_frames(ATTACK_MS).max(1);
    let decay = ms_to_frames(DECAY_MS).max(1);
    let release = ms_to_frames(RELEASE_MS).max(1);
    if frame >= total {
        return 0;
    }
    if frame < attack {
        (frame as i64 * 100) / attack as i64
    } else if frame < attack + decay {
        let delta = (100 - SUSTAIN_PERCENT) * (frame - attack) as i64 / decay as i64;
        100 - delta
    } else if frame + release >= total {
        let remaining = total.saturating_sub(frame) as i64;
        (SUSTAIN_PERCENT * remaining / release as i64).max(0)
    } else {
        SUSTAIN_PERCENT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mix_sound(sound: Sound, frames: usize) -> Vec<i16> {
        let mut audio = Audio::new();
        assert!(audio.play(sound));
        let mut buffer = vec![0i16; frames * CHANNELS];
        audio.mix_into(&mut buffer);
        buffer
    }

    #[test]
    fn sounds_produce_non_silent_finite_samples() {
        for sound in [
            Sound::Boot,
            Sound::Click,
            Sound::Error,
            Sound::Notify,
            Sound::Ok,
        ] {
            let samples = mix_sound(sound, ms_to_frames(500) as usize);
            assert!(
                samples.iter().any(|sample| *sample != 0),
                "{sound:?} silent"
            );
            assert!(samples
                .iter()
                .all(|sample| *sample >= i16::MIN && *sample <= i16::MAX));
        }
    }

    #[test]
    fn mixer_clamps_instead_of_wrapping() {
        let mut audio = Audio::new();
        for _ in 0..VOICES {
            assert!(audio.play(Sound::Boot));
        }
        let mut buffer = vec![0i16; ms_to_frames(200) as usize * CHANNELS];
        audio.mix_into(&mut buffer);
        assert!(buffer
            .iter()
            .any(|sample| *sample == i16::MAX || *sample == i16::MIN));
        assert!(buffer
            .iter()
            .all(|sample| *sample >= i16::MIN && *sample <= i16::MAX));
    }

    #[test]
    fn envelope_decays_towards_the_end() {
        let mut audio = Audio::new();
        assert!(audio.play_tone(440, 120));
        let frames = ms_to_frames(120) as usize;
        let mut buffer = vec![0i16; frames * CHANNELS];
        audio.mix_into(&mut buffer);
        let peak = |range: std::ops::Range<usize>| {
            range
                .map(|frame| buffer[frame * CHANNELS].unsigned_abs())
                .max()
                .unwrap_or(0)
        };
        let early = peak(0..frames / 4);
        let late = peak(frames.saturating_sub(frames / 8)..frames);
        assert!(early > 1000, "early peak too small: {early}");
        assert!(
            late < early / 2,
            "envelope did not decay: {early} -> {late}"
        );
    }

    #[test]
    fn zero_length_buffer_is_a_no_op() {
        let mut audio = Audio::new();
        audio.play(Sound::Boot);
        audio.mix_into(&mut []);
    }

    #[test]
    fn mute_produces_silence() {
        let mut audio = Audio::new();
        audio.set_volume(0);
        assert!(!audio.play(Sound::Boot));
        let mut buffer = vec![7i16; 64];
        audio.mix_into(&mut buffer);
        assert!(buffer.iter().all(|sample| *sample == 0));
    }
}
