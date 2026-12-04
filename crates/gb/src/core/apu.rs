mod channel;
mod envelope;
mod noise_channel;
mod pulse_channel;
mod wave_channel;

use crate::bitflags;

use crate::GameBoyConfig;
use channel::{ApuChannel, Dac, LengthCountedChannel};
use noise_channel::NoiseChannel;
use pulse_channel::PulseChannel;
use wave_channel::WaveChannel;

/// Output sample rate of [`Apu::take_pcm`] in Hz.
pub const SAMPLE_RATE: u32 = 48_000;
/// DMG CPU clock in Hz (`4194304`). The APU is ticked once per four T-cycles.
pub const CPU_CLOCK_HZ: u32 = 4_194_304;
/// Capacity of the PCM ring in `i16` values (2048 interleaved stereo frames).
///
/// 8 KiB is about 42 ms at 48 kHz: enough slack for one delayed frame. When the
/// ring is full, new samples are dropped instead of blocking the emulator.
pub const PCM_CAPACITY: usize = 4096;
/// Scale applied after summing the four channels and `NR50` volume.
///
/// Four channels at full volume are `4 * 15 * 8 = 480` before scaling; `64`
/// maps that to 30720, just below `i16::MAX` (32767). Clamping afterwards keeps
/// pathological register combinations from wrapping.
const MIX_GAIN: i32 = 64;

bitflags! {
    struct ChannelsControl: u8 {
        const VIN_LEFT  = 1 << 7;
        const VOL_LEFT  = 7 << 4;
        const VIN_RIGHT = 1 << 3;
        const VOL_RIGHT = 7;
    }
}

impl ChannelsControl {
    fn vol_left(&self) -> u8 {
        (self.bits() >> 4) & 7
    }

    fn vol_right(&self) -> u8 {
        self.bits() & 7
    }
}

bitflags! {
    struct ChannelsSelection: u8 {
        const NOISE_LEFT   = 1 << 7;
        const WAVE_LEFT    = 1 << 6;
        const PULSE2_LEFT  = 1 << 5;
        const PULSE1_LEFT  = 1 << 4;
        const NOISE_RIGHT  = 1 << 3;
        const WAVE_RIGHT   = 1 << 2;
        const PULSE2_RIGHT = 1 << 1;
        const PULSE1_RIGHT = 1 << 0;
    }
}

pub struct Apu {
    pulse1: Dac<LengthCountedChannel<PulseChannel>>,
    pulse2: Dac<LengthCountedChannel<PulseChannel>>,
    wave: Dac<LengthCountedChannel<WaveChannel>>,
    noise: Dac<LengthCountedChannel<NoiseChannel>>,

    channels_control: ChannelsControl,
    channels_selection: ChannelsSelection,

    power: bool,

    /// Fixed-point sample accumulator: `SAMPLE_RATE * 4` is added per APU tick
    /// (one tick = four T-cycles) and `CPU_CLOCK_HZ` is subtracted whenever a
    /// sample is emitted. This reproduces 48000 Hz exactly from the CPU clock.
    sample_accumulator: u32,

    /// Interleaved stereo PCM ring (`L, R, L, R, ...`).
    pcm: [i16; PCM_CAPACITY],
    pcm_read: usize,
    pcm_write: usize,
    pcm_len: usize,
    /// Stereo frames dropped because the ring was full.
    pcm_dropped: u64,
    /// One-pole DC blocker (the DMG's output coupling capacitors). Without it
    /// an enabled channel at digital level 0 would hold a constant negative
    /// offset instead of silence.
    dc_in_left: i32,
    dc_out_left: i32,
    dc_in_right: i32,
    dc_out_right: i32,

    /// Stores the value of the 4th bit (5th in double speed mode) of the divider
    /// as sequencer clocks are controlled by the divider
    divider_sequencer_clock_bit: bool,

    /// The frame sequencer position, the frame sequencer has 8 positions
    /// from 1 to 8 in this emulator (as it is incremented before use)
    /// In each position some components are clocked.
    /// Length counters are clocked in positions 1, 3, 5, 7
    /// Volume Envelops are clocked in positions 8
    /// Sweeps          are clocked in positions 3, 7
    sequencer_position: i8,

    // Keep track when to clock the APU, it should be clocked every 4 tcycles
    // this is to keep working normally even in CPU double speed mode
    clocks_counter: u8,

    config: GameBoyConfig,
}

impl Apu {
    pub fn new(config: GameBoyConfig) -> Self {
        Self {
            channels_control: ChannelsControl::from_bits_truncate(0),
            channels_selection: ChannelsSelection::from_bits_truncate(0),
            power: false,

            sample_accumulator: 0,
            pcm: [0; PCM_CAPACITY],
            pcm_read: 0,
            pcm_write: 0,
            pcm_len: 0,
            pcm_dropped: 0,

            dc_in_left: 0,
            dc_out_left: 0,
            dc_in_right: 0,
            dc_out_right: 0,

            pulse1: Dac::new(LengthCountedChannel::new(PulseChannel::default(), 64)),
            pulse2: Dac::new(LengthCountedChannel::new(PulseChannel::default(), 64)),
            wave: Dac::new(LengthCountedChannel::new(WaveChannel::new(config), 256)),
            noise: Dac::new(LengthCountedChannel::new(NoiseChannel::default(), 64)),
            divider_sequencer_clock_bit: false,
            sequencer_position: 0,
            clocks_counter: 0,

            config,
        }
    }

    pub fn new_skip_boot_rom(config: GameBoyConfig) -> Self {
        let mut apu = Self::new(config);

        // after boot_rom state
        apu.pulse1.channel_mut().write_pattern_duty(2);
        apu.pulse1
            .channel_mut()
            .envelope_mut()
            .write_envelope_register(0xF3);
        apu.noise.write_sound_length(0x3F);
        apu.channels_control = ChannelsControl::from_bits_truncate(0x77);
        apu.channels_selection = ChannelsSelection::from_bits_truncate(0xF3);
        apu.pulse1.set_enable(true);
        apu.wave.set_dac_enable(false);
        apu.power = true;

        apu
    }

    pub fn read_register(&mut self, addr: u16) -> u8 {
        match addr {
            0xFF10 => 0x80 | self.pulse1.channel_mut().read_sweep_register(),
            0xFF11 => 0x3F | (self.pulse1.channel_mut().read_pattern_duty() << 6),
            0xFF12 => self.pulse1.channel().envelope().read_envelope_register(),
            0xFF13 => 0xFF,
            0xFF14 => 0xBF | ((self.pulse1.read_length_enable() as u8) << 6),

            0xFF15 => 0xFF,
            0xFF16 => 0x3F | (self.pulse2.channel_mut().read_pattern_duty() << 6),
            0xFF17 => self.pulse2.channel().envelope().read_envelope_register(),
            0xFF18 => 0xFF,
            0xFF19 => 0xBF | ((self.pulse2.read_length_enable() as u8) << 6),

            0xFF1A => 0x7F | ((self.wave.dac_enabled() as u8) << 7),
            0xFF1B => 0xFF,
            0xFF1C => 0x9F | ((self.wave.channel().read_volume()) << 5),
            0xFF1D => 0xFF,
            0xFF1E => 0xBF | ((self.wave.read_length_enable() as u8) << 6),

            0xFF1F => 0xFF,
            0xFF20 => 0xFF,
            0xFF21 => self.noise.channel().envelope().read_envelope_register(),
            0xFF22 => self.noise.channel().read_noise_register(),
            0xFF23 => 0xBF | ((self.noise.read_length_enable() as u8) << 6),

            0xFF24 => self.channels_control.bits(),
            0xFF25 => self.channels_selection.bits(),
            0xFF26 => {
                0x70 | ((self.power as u8) << 7)
                    | ((self.noise.enabled() as u8) << 3)
                    | ((self.wave.enabled() as u8) << 2)
                    | ((self.pulse2.enabled() as u8) << 1)
                    | self.pulse1.enabled() as u8
            }

            0xFF27..=0xFF2F => 0xFF,

            0xFF30..=0xFF3F => self.wave.channel().read_buffer((addr & 0xF) as u8),
            _ => unreachable!(),
        }
    }

    pub fn write_register(&mut self, addr: u16, data: u8) {
        // `addr % 5 != 2` will be true if its not a length counter register,
        // as these are not affected by power off, but `addr % 5 != 2` also
        // includes `0xFF25` and we don't want to be able to write to it
        if !self.power && addr <= 0xFF25 && (addr % 5 != 2 || addr == 0xFF25) {
            return;
        }

        let is_length_clock_next = self.is_length_clock_next();

        match addr {
            0xFF10 => self.pulse1.channel_mut().write_sweep_register(data),
            0xFF11 => {
                if self.power {
                    self.pulse1.channel_mut().write_pattern_duty(data >> 6);
                }

                self.pulse1.write_sound_length(data & 0x3F);
            }
            0xFF12 => {
                self.pulse1
                    .channel_mut()
                    .envelope_mut()
                    .write_envelope_register(data);

                self.pulse1.set_dac_enable(data & 0xF8 != 0);
            }
            0xFF13 => {
                let freq = (self.pulse1.channel().frequency() & 0xFF00) | data as u16;
                self.pulse1.channel_mut().write_frequency(freq);
            }
            0xFF14 => {
                let freq =
                    (self.pulse1.channel().frequency() & 0xFF) | (((data as u16) & 0x7) << 8);
                self.pulse1.channel_mut().write_frequency(freq);

                Self::write_channel_length_enable_and_trigger(
                    &mut *self.pulse1,
                    is_length_clock_next,
                    data,
                );
            }

            0xFF15 => {}
            0xFF16 => {
                if self.power {
                    self.pulse2.channel_mut().write_pattern_duty(data >> 6);
                }

                self.pulse2.write_sound_length(data & 0x3F);
            }
            0xFF17 => {
                self.pulse2
                    .channel_mut()
                    .envelope_mut()
                    .write_envelope_register(data);

                self.pulse2.set_dac_enable(data & 0xF8 != 0);
            }
            0xFF18 => {
                let freq = (self.pulse2.channel().frequency() & 0xFF00) | data as u16;
                self.pulse2.channel_mut().write_frequency(freq);
            }
            0xFF19 => {
                let freq =
                    (self.pulse2.channel().frequency() & 0xFF) | (((data as u16) & 0x7) << 8);
                self.pulse2.channel_mut().write_frequency(freq);

                Self::write_channel_length_enable_and_trigger(
                    &mut *self.pulse2,
                    is_length_clock_next,
                    data,
                );
            }

            0xFF1A => {
                self.wave.set_dac_enable(data & 0x80 != 0);
            }
            0xFF1B => {
                self.wave.write_sound_length(data);
            }
            0xFF1C => self.wave.channel_mut().write_volume((data >> 5) & 3),
            0xFF1D => {
                let freq = (self.wave.channel().frequency() & 0xFF00) | data as u16;
                self.wave.channel_mut().write_frequency(freq);
            }
            0xFF1E => {
                let freq = (self.wave.channel().frequency() & 0xFF) | (((data as u16) & 0x7) << 8);
                self.wave.channel_mut().write_frequency(freq);

                Self::write_channel_length_enable_and_trigger(
                    &mut *self.wave,
                    is_length_clock_next,
                    data,
                );
            }

            0xFF1F => {}
            0xFF20 => self.noise.write_sound_length(data & 0x3F),
            0xFF21 => {
                self.noise
                    .channel_mut()
                    .envelope_mut()
                    .write_envelope_register(data);

                self.noise.set_dac_enable(data & 0xF8 != 0);
            }
            0xFF22 => self.noise.channel_mut().write_noise_register(data),
            0xFF23 => {
                Self::write_channel_length_enable_and_trigger(
                    &mut *self.noise,
                    is_length_clock_next,
                    data,
                );
            }

            0xFF24 => self.channels_control = ChannelsControl::from_bits_truncate(data),
            0xFF25 => self.channels_selection = ChannelsSelection::from_bits_truncate(data),

            0xFF26 => {
                let new_power = data & 0x80 != 0;
                if self.power && !new_power {
                    self.power_off();
                } else if !self.power && new_power {
                    self.power_on();
                }

                // update `self.power` after `power_off`, because we
                // need to be able to write zeros to registers normally
                self.power = new_power;
            }

            0xFF27..=0xFF2F => {
                // unused
            }

            0xFF30..=0xFF3F => {
                self.wave
                    .channel_mut()
                    .write_buffer((addr & 0xF) as u8, data);
            }
            _ => unreachable!(),
        }
    }

    pub fn read_pcm12(&self) -> u8 {
        let p1 = self.pulse1.output() & 0xF;
        let p2 = self.pulse2.output() & 0xF;

        (p2 << 4) | p1
    }

    pub fn read_pcm34(&self) -> u8 {
        let p1 = self.wave.output() & 0xF;
        let p2 = self.noise.output() & 0xF;

        (p2 << 4) | p1
    }

    /// Copy buffered PCM into `out` (interleaved stereo `i16`, 48 kHz).
    ///
    /// Returns the number of `i16` values written (always even). Samples that
    /// do not fit stay in the ring for the next call.
    pub fn take_pcm(&mut self, out: &mut [i16]) -> usize {
        let count = out.len().min(self.pcm_len) & !1;
        for slot in out.iter_mut().take(count) {
            *slot = self.pcm[self.pcm_read];
            self.pcm_read = (self.pcm_read + 1) % PCM_CAPACITY;
        }
        self.pcm_len -= count;
        count
    }

    /// Number of buffered `i16` values (stereo pairs).
    pub fn pcm_available(&self) -> usize {
        self.pcm_len
    }

    /// Stereo frames dropped because [`take_pcm`](Self::take_pcm) was too slow.
    pub fn pcm_dropped(&self) -> u64 {
        self.pcm_dropped
    }

    /// The APU is clocked by the divider, on the falling edge of the bit 12
    /// of the divider, this is needed since the divider can be clocked manually
    /// by resetting it to 0 on write
    pub fn clock(&mut self, double_speed: bool, divider: u8) {
        // 2 in normal speed, 1 in double speed
        let clocks = (!double_speed) as u8 + 1;

        self.clocks_counter += clocks;
        if self.clocks_counter >= 2 {
            self.clocks_counter -= 2;
        } else {
            // don't do anything, wait for the next cycle
            return;
        }

        // One APU tick is four T-cycles (4194304 / 4 = 1048576 Hz). Emit a
        // 48 kHz sample whenever enough CPU time has accumulated.
        self.sample_accumulator += SAMPLE_RATE * 4;
        while self.sample_accumulator >= CPU_CLOCK_HZ {
            self.sample_accumulator -= CPU_CLOCK_HZ;
            self.push_output();
        }

        if !self.power {
            return;
        }

        self.pulse1.channel_mut().clock();
        self.pulse2.channel_mut().clock();
        self.wave.channel_mut().clock();
        self.noise.channel_mut().clock();

        let old_div_sequencer_bit = self.divider_sequencer_clock_bit;
        let bit = if double_speed { 5 } else { 4 };
        let new_div_sequencer_bit = (divider >> bit) & 1 == 1;

        self.divider_sequencer_clock_bit = new_div_sequencer_bit;

        if old_div_sequencer_bit && !new_div_sequencer_bit {
            self.sequencer_position += 1;

            match self.sequencer_position {
                1 | 5 => {
                    self.pulse1.clock_length_counter();
                    self.pulse2.clock_length_counter();
                    self.wave.clock_length_counter();
                    self.noise.clock_length_counter();
                }
                3 | 7 => {
                    self.pulse1.channel_mut().clock_sweeper();
                    self.pulse1.clock_length_counter();
                    self.pulse2.clock_length_counter();
                    self.wave.clock_length_counter();
                    self.noise.clock_length_counter();
                }
                8 => {
                    self.pulse1.channel_mut().envelope_mut().clock();
                    self.pulse2.channel_mut().envelope_mut().clock();
                    self.noise.channel_mut().envelope_mut().clock();
                    self.sequencer_position = 0;
                }
                0 | 2 | 4 | 6 => {}
                _ => unreachable!(),
            }
        }
    }
}

impl Apu {
    fn push_output(&mut self) {
        let (left, right) = if self.power {
            self.mix_sample()
        } else {
            (0, 0)
        };
        self.push_sample(left, right);
    }

    /// Sum the four channels, apply `NR50` volume per side and `NR51` panning,
    /// then clamp to `i16`.
    ///
    /// A DAC level of 0..=15 is centred around 7.5 (`level * 2 - 15`), so a
    /// channel that is off contributes nothing. The one-pole DC blocker below
    /// then removes the remaining offset (volume < 15, long silences) like the
    /// DMG's output coupling capacitors.
    fn mix_sample(&mut self) -> (i16, i16) {
        let channels = [
            (self.pulse1.dac_output(), self.pulse1.enabled()),
            (self.pulse2.dac_output(), self.pulse2.enabled()),
            (self.wave.dac_output(), self.wave.enabled()),
            (self.noise.dac_output(), self.noise.enabled()),
        ];
        let pan = self.channels_selection.bits();
        let left_volume = i32::from(self.channels_control.vol_left()) + 1;
        let right_volume = i32::from(self.channels_control.vol_right()) + 1;
        let mut left = 0i32;
        let mut right = 0i32;
        for (index, (output, enabled)) in channels.iter().enumerate() {
            if !enabled {
                continue;
            }
            let centered = i32::from(*output) * 2 - 15;
            // NR51: bits 0..3 select the right side, bits 4..7 the left side.
            if pan & (1 << index) != 0 {
                right += centered * right_volume;
            }
            if pan & (1 << (index + 4)) != 0 {
                left += centered * left_volume;
            }
        }
        let clamp = |value: i64| {
            value.clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16
        };
        (
            clamp(self.dc_block_left(i64::from(left * MIX_GAIN))),
            clamp(self.dc_block_right(i64::from(right * MIX_GAIN))),
        )
    }

    /// High-pass one channel: `y = x - x[-1] + alpha * y[-1]` with
    /// `alpha = 255/256` (~5 ms time constant at 48 kHz).
    fn dc_block_left(&mut self, sample: i64) -> i64 {
        let out = sample - i64::from(self.dc_in_left) + i64::from(self.dc_out_left) * 255 / 256;
        self.dc_in_left = sample as i32;
        self.dc_out_left = out.clamp(-40_000, 40_000) as i32;
        out
    }

    fn dc_block_right(&mut self, sample: i64) -> i64 {
        let out = sample - i64::from(self.dc_in_right) + i64::from(self.dc_out_right) * 255 / 256;
        self.dc_in_right = sample as i32;
        self.dc_out_right = out.clamp(-40_000, 40_000) as i32;
        out
    }

    /// Append one stereo frame; drop it when the ring is full.
    fn push_sample(&mut self, left: i16, right: i16) {
        if self.pcm_len + 2 > PCM_CAPACITY {
            self.pcm_dropped = self.pcm_dropped.wrapping_add(1);
            return;
        }
        let write = self.pcm_write;
        self.pcm[write] = left;
        self.pcm[write + 1] = right;
        self.pcm_write = (write + 2) % PCM_CAPACITY;
        self.pcm_len += 2;
    }

    fn power_off(&mut self) {
        for i in 0xFF10..=0xFF25 {
            self.write_register(i, 0);
        }

        // The coupling capacitors discharge; start the next session at zero.
        self.dc_in_left = 0;
        self.dc_out_left = 0;
        self.dc_in_right = 0;
        self.dc_out_right = 0;

        self.pulse1.set_enable(false);
        self.pulse2.set_enable(false);
        self.wave.set_enable(false);
        self.noise.set_enable(false);
    }

    fn power_on(&mut self) {
        self.sequencer_position = 0;

        // Special case where if the APU is turned on and bit 4 (5 in double speed)
        // of the divider is set, the APU will delay the next clock, so it will take
        // 2 clocks to reach the first event in the sequencer instead of 1
        //
        // See: SameSuite test apu/div_write_trigger_10, Note: In the test it describes
        // that the APU `skips` the first event and not delay it which is wrong
        if self.divider_sequencer_clock_bit {
            self.sequencer_position = -1;
        }

        self.pulse1.channel_mut().reset_sequencer();
        self.pulse2.channel_mut().reset_sequencer();
        self.wave.channel_mut().reset_buffer_index();

        if !self.config.is_dmg {
            // reset length counters in CGB
            self.pulse1.reset_length_counter();
            self.pulse2.reset_length_counter();
            self.wave.reset_length_counter();
            self.noise.reset_length_counter();
        }
    }

    /// determines if the next frame sequencer clock is going to include
    /// clocking the length counter
    fn is_length_clock_next(&self) -> bool {
        (self.sequencer_position + 1) % 2 != 0
    }

    /// write the top 2 bits of NRx4 registers and runs the obsecure
    /// behaviour of clocking the length counter
    fn write_channel_length_enable_and_trigger<C: ApuChannel>(
        channel: &mut LengthCountedChannel<C>,
        is_length_clock_next: bool,
        data: u8,
    ) {
        let old_length_enable = channel.read_length_enable();
        let new_length_enable = (data >> 6) & 1 == 1;
        channel.write_length_enable(new_length_enable);

        // obsecure behaviour: if the length decrement is enabled now (was not),
        // and the sequencer will not clock length, then clock it now
        if !is_length_clock_next && !old_length_enable && new_length_enable {
            channel.clock_length_counter();
        }

        if data & 0x80 != 0 {
            // trigger length, which would trigger the channel inside
            channel.trigger_length(!is_length_clock_next);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    /// Number of `Apu::clock` calls in one emulated second: the APU ticks once
    /// per four T-cycles at 4194304 Hz.
    const TICKS_PER_SECOND: u32 = CPU_CLOCK_HZ / 4;

    fn new_apu() -> Apu {
        Apu::new_skip_boot_rom(GameBoyConfig { is_dmg: true })
    }

    /// Clock `ticks` APU ticks and return all PCM produced meanwhile.
    ///
    /// The DIV register feeds the frame sequencer; it increments at 16384 Hz,
    /// i.e. every 64 APU ticks.
    fn run_ticks(apu: &mut Apu, ticks: u32) -> Vec<i16> {
        let mut pcm = Vec::new();
        let mut buffer = [0i16; 1024];
        let mut tick = 0u32;
        while tick < ticks {
            let chunk = (ticks - tick).min(512);
            for _ in 0..chunk {
                apu.clock(false, (tick / 64) as u8);
                tick += 1;
            }
            loop {
                let count = apu.take_pcm(&mut buffer);
                if count == 0 {
                    break;
                }
                pcm.extend_from_slice(&buffer[..count]);
            }
        }
        pcm
    }

    fn right_channel(pcm: &[i16]) -> Vec<i16> {
        pcm.chunks_exact(2).map(|frame| frame[1]).collect()
    }

    fn configure_square(apu: &mut Apu, frequency_x: u16, duty: u8) {
        apu.write_register(0xFF26, 0x80); // power on
        apu.write_register(0xFF24, 0x77); // both sides, max volume
        apu.write_register(0xFF25, 0x11); // pulse 1 on left and right
        apu.write_register(0xFF11, (duty & 3) << 6);
        apu.write_register(0xFF12, 0xF0); // volume 15, no envelope
        apu.write_register(0xFF13, (frequency_x & 0xFF) as u8);
        apu.write_register(0xFF14, 0x80 | ((frequency_x >> 8) as u8 & 0x07));
    }

    fn positive_crossings(samples: &[i16]) -> Vec<usize> {
        let mut crossings = Vec::new();
        for index in 1..samples.len() {
            if samples[index - 1] <= 0 && samples[index] > 0 {
                crossings.push(index);
            }
        }
        crossings
    }

    #[test]
    fn sample_rate_is_exactly_48khz() {
        let mut apu = new_apu();
        let pcm = run_ticks(&mut apu, TICKS_PER_SECOND);
        // 48 kHz stereo -> 96000 i16 values per second.
        assert_eq!(pcm.len(), SAMPLE_RATE as usize * 2);
        assert_eq!(apu.pcm_dropped(), 0);
    }

    #[test]
    fn square_period_matches_131072_over_2048_minus_x() {
        // x = 1798 -> 131072 / 250 = 524.288 Hz.
        const X: u16 = 1798;
        let expected_hz = 131_072.0f64 / f64::from(2048 - X);
        let mut apu = new_apu();
        configure_square(&mut apu, X, 2); // 50 % duty
        let pcm = run_ticks(&mut apu, TICKS_PER_SECOND);
        let right = right_channel(&pcm);
        let crossings = positive_crossings(&right);
        assert!(crossings.len() > 400, "too few crossings: {}", crossings.len());
        let first = *crossings.first().unwrap() as f64;
        let last = *crossings.last().unwrap() as f64;
        let measured_hz = (crossings.len() - 1) as f64 * SAMPLE_RATE as f64 / (last - first);
        let error = (measured_hz - expected_hz).abs() / expected_hz;
        assert!(
            error < 0.01,
            "measured {measured_hz:.2} Hz, expected {expected_hz:.2} Hz ({error:.3})"
        );
    }

    #[test]
    fn duty_cycle_125_and_50_percent() {
        fn high_fraction(duty: u8) -> f64 {
            let mut apu = new_apu();
            configure_square(&mut apu, 1798, duty);
            let pcm = run_ticks(&mut apu, TICKS_PER_SECOND / 2);
            let right = right_channel(&pcm);
            // Skip 50 ms so the trigger/settling edge does not skew the ratio.
            let start = 2400.min(right.len() / 2);
            let high = right[start..].iter().filter(|sample| **sample > 0).count();
            high as f64 / (right.len() - start) as f64
        }
        let duty_12 = high_fraction(0);
        let duty_50 = high_fraction(2);
        assert!(
            (duty_12 - 0.125).abs() < 0.03,
            "12.5 % duty measured {duty_12:.3}"
        );
        assert!(
            (duty_50 - 0.5).abs() < 0.05,
            "50 % duty measured {duty_50:.3}"
        );
    }

    #[test]
    fn envelope_decreases_volume() {
        let mut apu = new_apu();
        configure_square(&mut apu, 1798, 2);
        // Volume 15, decreasing, period 3 (one step every 3 * 64 Hz).
        apu.write_register(0xFF12, 0xF3);
        apu.write_register(0xFF14, 0x80 | (1798u16 >> 8) as u8);

        let peak = |pcm: &[i16]| right_channel(pcm).into_iter().max().unwrap_or(0);
        let early = peak(&run_ticks(&mut apu, TICKS_PER_SECOND / 20));
        assert!(early > 0);
        // Envelope clocks at 64 Hz; period 3 drops one level every ~47 ms, so
        // after 300 ms roughly six steps are gone but the channel is not off.
        let _ = run_ticks(&mut apu, TICKS_PER_SECOND * 3 / 10);
        let late = peak(&run_ticks(&mut apu, TICKS_PER_SECOND / 20));
        assert!(
            late > 0 && i64::from(late) < i64::from(early) * 85 / 100,
            "envelope did not decay: early {early}, late {late}"
        );
    }

    #[test]
    fn noise_lfsr_is_deterministic() {
        fn capture() -> Vec<i16> {
            let mut apu = new_apu();
            apu.write_register(0xFF26, 0x80);
            apu.write_register(0xFF24, 0x77);
            apu.write_register(0xFF25, 0x88); // noise on both sides
            apu.write_register(0xFF21, 0xF0); // volume 15, no envelope
            apu.write_register(0xFF22, 0x44); // shift 4, divisor 4, 15-bit
            apu.write_register(0xFF23, 0x80); // trigger
            run_ticks(&mut apu, TICKS_PER_SECOND / 10)
        }
        let first = capture();
        let second = capture();
        assert_eq!(first, second, "LFSR output is not deterministic");
        assert!(first.iter().any(|sample| *sample != 0));
        let distinct = first.iter().collect::<alloc::collections::BTreeSet<_>>();
        assert!(distinct.len() >= 2, "noise output is constant");
    }

    #[test]
    fn nr52_power_off_produces_silence() {
        let mut apu = new_apu();
        configure_square(&mut apu, 1798, 2);
        let playing = run_ticks(&mut apu, TICKS_PER_SECOND / 10);
        assert!(playing.iter().any(|sample| *sample != 0));

        apu.write_register(0xFF26, 0x00);
        assert_eq!(apu.read_register(0xFF26) & 0x80, 0);
        let silent = run_ticks(&mut apu, TICKS_PER_SECOND / 10);
        assert!(!silent.is_empty());
        assert!(
            silent.iter().all(|sample| *sample == 0),
            "APU still produced samples while powered off"
        );
    }

    #[test]
    fn nr51_pans_left_and_right() {
        let mut apu = new_apu();
        configure_square(&mut apu, 1798, 2);

        // Pulse 1 right only (bit 0), left silent.
        apu.write_register(0xFF25, 0x01);
        let pcm = run_ticks(&mut apu, TICKS_PER_SECOND / 5);
        assert!(pcm.chunks_exact(2).all(|frame| frame[0] == 0));
        assert!(pcm.chunks_exact(2).any(|frame| frame[1] != 0));

        // Pulse 1 left only (bit 4), right silent. The DC blocker needs a few
        // milliseconds to discharge the previous right-channel signal.
        apu.write_register(0xFF25, 0x10);
        let pcm = run_ticks(&mut apu, TICKS_PER_SECOND / 5);
        let settled = &pcm[1000..];
        assert!(settled.chunks_exact(2).all(|frame| frame[1] == 0));
        assert!(settled.chunks_exact(2).any(|frame| frame[0] != 0));
    }

    #[test]
    fn wave_channel_plays_wave_ram() {
        let mut apu = new_apu();
        apu.write_register(0xFF26, 0x80);
        apu.write_register(0xFF24, 0x77);
        apu.write_register(0xFF25, 0x44); // wave on both sides
        apu.write_register(0xFF1A, 0x80); // DAC on
        apu.write_register(0xFF1B, 0x00);
        apu.write_register(0xFF1C, 0x20); // 100 % volume
        apu.write_register(0xFF1D, 0x00);
        for offset in 0..16u16 {
            apu.write_register(0xFF30 + offset, (offset as u8) * 0x11);
        }
        apu.write_register(0xFF1E, 0x80); // trigger
        let pcm = run_ticks(&mut apu, TICKS_PER_SECOND / 5);
        let right = right_channel(&pcm);
        assert!(right.iter().any(|sample| *sample != 0), "wave silent");
        let distinct = right.iter().collect::<alloc::collections::BTreeSet<_>>();
        assert!(distinct.len() > 3, "wave RAM pattern not audible");
    }
}
