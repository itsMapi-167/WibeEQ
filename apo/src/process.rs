use wibeeq_common::{ParamSet, ParamSlot};
use wibeeq_dsp::EqChain;

/// Real-time EQ core owned by a single audio thread.
/// Parameter updates arrive through a seqlock slot; a panic anywhere in the
/// DSP flips the core into a permanent silent passthrough instead of
/// crashing the host process.
pub struct ApoCore {
    chain: EqChain,
    scratch_l: Vec<f64>,
    scratch_r: Vec<f64>,
    last_seq: u64,
    failed: bool,
}

impl ApoCore {
    pub fn new(sample_rate: f64) -> Self {
        Self {
            chain: EqChain::new(sample_rate),
            scratch_l: Vec::new(),
            scratch_r: Vec::new(),
            last_seq: 0,
            failed: false,
        }
    }

    pub fn sample_rate(&self) -> f64 {
        self.chain.sample_rate()
    }

    pub fn set_sample_rate(&mut self, fs: f64) {
        if (fs - self.chain.sample_rate()).abs() > 0.5 {
            self.chain.set_sample_rate(fs);
        }
    }

    pub fn apply_set(&mut self, set: &ParamSet) {
        let count = set.count as usize;
        self.chain.set_preamp_db(set.preamp_db);
        self.chain.set_bypass(set.bypass);
        if self.chain.bands().len() != count {
            self.chain.clear_bands();
            for b in &set.bands[..count] {
                self.chain.add_band(*b);
            }
        } else {
            for (i, b) in set.bands[..count].iter().enumerate() {
                self.chain.set_band(i, *b);
            }
        }
    }

    pub fn poll_params(&mut self, slot: &ParamSlot) {
        if let Some(set) = slot.read(&mut self.last_seq) {
            self.apply_set(&set);
        }
    }

    /// In-place processing of an interleaved f32 buffer.
    /// Channels beyond the first two are left untouched.
    pub fn process_interleaved(&mut self, buf: &mut [f32], channels: usize, slot: &ParamSlot) {
        self.poll_params(slot);
        if self.failed || channels == 0 || buf.is_empty() {
            return;
        }
        let frames = buf.len() / channels;
        if frames == 0 {
            return;
        }
        self.scratch_l.clear();
        self.scratch_r.clear();
        self.scratch_l.reserve(frames);
        self.scratch_r.reserve(frames);
        for f in 0..frames {
            self.scratch_l.push(buf[f * channels] as f64);
            self.scratch_r.push(buf[f * channels + 1 % channels] as f64);
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.chain.process(&mut self.scratch_l, &mut self.scratch_r);
        }));
        match result {
            Ok(()) => {
                for f in 0..frames {
                    buf[f * channels] = self.scratch_l[f] as f32;
                    buf[f * channels + 1 % channels] = self.scratch_r[f] as f32;
                }
            }
            Err(_) => self.failed = true,
        }
    }

    pub fn failed(&self) -> bool {
        self.failed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wibeeq_dsp::{Band, Preset};

    fn sine(freq: f64, fs: f64, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| (2.0 * std::f64::consts::PI * freq * i as f64 / fs).sin() as f32 * 0.5)
            .collect()
    }

    fn rms(x: &[f32]) -> f64 {
        (x.iter().map(|v| (*v as f64) * (*v as f64)).sum::<f64>() / x.len() as f64).sqrt()
    }

    #[test]
    fn applies_preset_from_slot() {
        let fs = 48_000.0;
        let slot = ParamSlot::new();
        let mut preset = Preset::default();
        preset.bands.push(Band::peak(1000.0, 12.0, 1.0));
        slot.write(ParamSet::from_preset(&preset));

        let mut core = ApoCore::new(fs);
        let n = 48_000;
        let mono = sine(1000.0, fs, n);
        let mut interleaved: Vec<f32> = Vec::with_capacity(n * 2);
        for s in &mono {
            interleaved.push(*s);
            interleaved.push(*s);
        }
        core.process_interleaved(&mut interleaved, 2, &slot);
        let out: Vec<f32> = interleaved.chunks(2).map(|c| c[0]).collect();
        // +12 dB ≈ ×3.98 on the steady-state tail
        let gain = rms(&out[n / 2..]) / rms(&mono[n / 2..]);
        assert!((gain - 3.98).abs() < 0.15, "gain = {gain}");
    }

    #[test]
    fn bypass_is_bit_exact() {
        let fs = 48_000.0;
        let slot = ParamSlot::new();
        let mut preset = Preset::default();
        preset.bands.push(Band::peak(1000.0, 12.0, 1.0));
        let mut set = ParamSet::from_preset(&preset);
        set.bypass = true;
        slot.write(set);

        let mut core = ApoCore::new(fs);
        let n = 48_000;
        let mut interleaved: Vec<f32> = Vec::with_capacity(n * 2);
        let src = sine(1000.0, fs, n);
        for s in &src {
            interleaved.push(*s);
            interleaved.push(*s);
        }
        core.process_interleaved(&mut interleaved, 2, &slot);
        // 50 ms ramp = 2400 frames at 48 kHz
        for f in 3000..n {
            assert_eq!(interleaved[f * 2], src[f], "frame {f}");
            assert_eq!(interleaved[f * 2 + 1], src[f]);
        }
    }

    #[test]
    fn failed_core_is_passthrough() {
        let fs = 48_000.0;
        let slot = ParamSlot::new();
        let mut core = ApoCore::new(fs);
        core.failed = true;
        let mut buf = vec![0.25f32; 8];
        let before = buf.clone();
        core.process_interleaved(&mut buf, 2, &slot);
        assert_eq!(buf, before);
    }

    #[test]
    fn mono_and_odd_channels() {
        let fs = 48_000.0;
        let slot = ParamSlot::new();
        let mut core = ApoCore::new(fs);
        let mut mono = sine(500.0, fs, 4096);
        let before = mono.clone();
        core.process_interleaved(&mut mono, 1, &slot);
        assert_eq!(mono, before, "unity preset must be transparent");

        let mut six = vec![0.1f32; 6 * 512];
        for (i, v) in six.iter_mut().enumerate() {
            *v = 0.1 + (i % 6) as f32 * 0.01;
        }
        let before = six.clone();
        core.process_interleaved(&mut six, 6, &slot);
        for f in 0..512 {
            assert_eq!(six[f * 6 + 2..f * 6 + 6], before[f * 6 + 2..f * 6 + 6]);
        }
    }
}
