use crate::biquad::{FilterParams, SmoothedFilter};

pub struct EqChain {
    fs: f64,
    params: Vec<FilterParams>,
    bands: Vec<SmoothedFilter>,
    preamp: f64,
    target_preamp: f64,
    preamp_coef: f64,
    bypass: bool,
    bypass_mix: f64,
    bypass_step: f64,
}

impl EqChain {
    pub fn new(fs: f64) -> Self {
        Self {
            fs,
            params: Vec::new(),
            bands: Vec::new(),
            preamp: 1.0,
            target_preamp: 1.0,
            preamp_coef: 1.0 - (-1.0 / (0.02 * fs)).exp(),
            bypass: false,
            bypass_mix: 0.0,
            bypass_step: 1.0 / (0.05 * fs),
        }
    }

    pub fn sample_rate(&self) -> f64 {
        self.fs
    }

    pub fn set_sample_rate(&mut self, fs: f64) {
        self.fs = fs;
        self.preamp_coef = 1.0 - (-1.0 / (0.02 * fs)).exp();
        self.bypass_step = 1.0 / (0.05 * fs);
        for (band, p) in self.bands.iter_mut().zip(&self.params) {
            *band = SmoothedFilter::new(p, fs);
        }
    }

    pub fn set_preamp_db(&mut self, db: f64) {
        self.target_preamp = 10f64.powf(db.clamp(-30.0, 30.0) / 20.0);
    }

    pub fn preamp_db(&self) -> f64 {
        20.0 * self.target_preamp.log10()
    }

    pub fn set_bypass(&mut self, bypass: bool) {
        self.bypass = bypass;
    }

    pub fn bypassed(&self) -> bool {
        self.bypass
    }

    pub fn bands(&self) -> &[FilterParams] {
        &self.params
    }

    pub fn set_band(&mut self, idx: usize, p: FilterParams) {
        let mut p = p;
        p.clamp_valid(self.fs);
        self.params[idx] = p;
        self.bands[idx].set_params(&p, self.fs);
    }

    pub fn add_band(&mut self, p: FilterParams) {
        let mut p = p;
        p.clamp_valid(self.fs);
        self.params.push(p);
        self.bands.push(SmoothedFilter::new(&p, self.fs));
    }

    pub fn remove_band(&mut self, idx: usize) {
        self.params.remove(idx);
        self.bands.remove(idx);
    }

    pub fn clear_bands(&mut self) {
        self.params.clear();
        self.bands.clear();
    }

    pub fn process(&mut self, left: &mut [f64], right: &mut [f64]) {
        debug_assert_eq!(left.len(), right.len());
        let bypass_target = if self.bypass { 1.0 } else { 0.0 };
        for i in 0..left.len() {
            let dry_l = left[i];
            let dry_r = right[i];
            let mut wl = dry_l;
            let mut wr = dry_r;
            for band in &mut self.bands {
                (wl, wr) = band.process(wl, wr);
            }
            wl *= self.preamp;
            wr *= self.preamp;
            self.preamp += (self.target_preamp - self.preamp) * self.preamp_coef;

            if self.bypass_mix != bypass_target {
                let d = bypass_target - self.bypass_mix;
                self.bypass_mix += d.signum() * self.bypass_step.min(d.abs());
            }
            let m = self.bypass_mix;
            if m == 0.0 {
                left[i] = wl;
                right[i] = wr;
            } else if m == 1.0 {
                left[i] = dry_l;
                right[i] = dry_r;
            } else {
                left[i] = wl + (dry_l - wl) * m;
                right[i] = wr + (dry_r - wr) * m;
            }
        }
    }

    pub fn total_response_db(&self, freq: f64) -> f64 {
        let mut db = self.preamp_db_for_response();
        for p in &self.params {
            db += crate::biquad::compute_coeffs(p, self.fs).magnitude_db(freq, self.fs);
        }
        db
    }

    fn preamp_db_for_response(&self) -> f64 {
        20.0 * self.target_preamp.log10()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    const FS: f64 = 48_000.0;

    fn sine(freq: f64, n: usize) -> Vec<f64> {
        (0..n)
            .map(|i| (2.0 * PI * freq * i as f64 / FS).sin())
            .collect()
    }

    fn rms(xs: &[f64]) -> f64 {
        (xs.iter().map(|x| x * x).sum::<f64>() / xs.len() as f64).sqrt()
    }

    #[test]
    fn empty_chain_is_transparent() {
        let mut chain = EqChain::new(FS);
        let mut l = sine(1000.0, 2048);
        let mut r = l.clone();
        let orig = l.clone();
        chain.process(&mut l, &mut r);
        for i in 0..l.len() {
            assert!((l[i] - orig[i]).abs() < 1e-12);
            assert!((r[i] - orig[i]).abs() < 1e-12);
        }
    }

    #[test]
    fn preamp_scales() {
        let mut chain = EqChain::new(FS);
        chain.set_preamp_db(-6.0206);
        let n = (FS as usize) / 10;
        let mut l = sine(1000.0, n * 4);
        let mut r = l.clone();
        chain.process(&mut l, &mut r);
        let tail = &l[n * 3..];
        let ratio = rms(tail) / rms(&sine(1000.0, n));
        assert!((ratio - 0.5).abs() < 0.01, "ratio {ratio}");
    }

    #[test]
    fn cascade_gains_sum() {
        let mut chain = EqChain::new(FS);
        chain.add_band(FilterParams::peak(1000.0, 6.0, 1.0));
        chain.add_band(FilterParams::peak(1000.0, 3.0, 1.0));
        let n = FS as usize;
        let mut l = sine(1000.0, n * 2);
        let mut r = l.clone();
        chain.process(&mut l, &mut r);
        let ratio = rms(&l[n..]) / rms(&sine(1000.0, n));
        let expected = 10f64.powf(9.0 / 20.0);
        assert!((ratio / expected - 1.0).abs() < 0.02, "ratio {ratio}");
    }

    #[test]
    fn bypass_toggle_is_smooth_and_exact() {
        let mut chain = EqChain::new(FS);
        chain.add_band(FilterParams::peak(1000.0, 12.0, 1.0));
        let sig = sine(1000.0, 8192);
        let mut l = sig.clone();
        let mut r = sig.clone();
        let mut prev = 0.0f64;
        let mut max_step = 0.0f64;
        for chunk_start in (0..8192).step_by(512) {
            if chunk_start == 2048 {
                chain.set_bypass(true);
            }
            if chunk_start == 6144 {
                chain.set_bypass(false);
            }
            chain.process(
                &mut l[chunk_start..chunk_start + 512],
                &mut r[chunk_start..chunk_start + 512],
            );
            for &y in &l[chunk_start..chunk_start + 512] {
                max_step = max_step.max((y - prev).abs());
                prev = y;
            }
        }
        assert!(max_step < 0.6, "max_step {max_step}");

        // after full ramp in bypass, output == dry
        let mut chain2 = EqChain::new(FS);
        chain2.add_band(FilterParams::peak(1000.0, 12.0, 1.0));
        chain2.set_bypass(true);
        let mut l2 = sine(1000.0, 8192);
        let mut r2 = l2.clone();
        chain2.process(&mut l2, &mut r2);
        let dry = sine(1000.0, 8192);
        for i in (FS as usize / 20)..8192 {
            assert!((l2[i] - dry[i]).abs() < 1e-9);
        }
    }

    #[test]
    fn response_matches_bands() {
        let mut chain = EqChain::new(FS);
        chain.add_band(FilterParams::peak(1000.0, 6.0, 1.0));
        chain.add_band(FilterParams::low_shelf(100.0, -3.0, DEFAULT_SHELF_SLOPE));
        let db = chain.total_response_db(1000.0);
        let expected = 6.0 + compute_shelf(1000.0, -3.0);
        assert!((db - expected).abs() < 0.1, "{db} vs {expected}");
    }

    fn compute_shelf(freq_at: f64, gain: f64) -> f64 {
        crate::biquad::compute_coeffs(
            &FilterParams::low_shelf(100.0, gain, DEFAULT_SHELF_SLOPE),
            FS,
        )
        .magnitude_db(freq_at, FS)
    }

    use crate::biquad::DEFAULT_SHELF_SLOPE;
}
