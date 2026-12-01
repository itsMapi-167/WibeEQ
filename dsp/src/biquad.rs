use std::f64::consts::PI;

pub const DEFAULT_SHELF_SLOPE: f64 = std::f64::consts::FRAC_1_SQRT_2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterType {
    Peak,
    LowShelf,
    HighShelf,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FilterParams {
    pub filter_type: FilterType,
    pub freq: f64,
    pub gain_db: f64,
    pub q: f64,
    pub shelf_slope: f64,
}

impl FilterParams {
    pub fn peak(freq: f64, gain_db: f64, q: f64) -> Self {
        Self {
            filter_type: FilterType::Peak,
            freq,
            gain_db,
            q,
            shelf_slope: DEFAULT_SHELF_SLOPE,
        }
    }

    pub fn low_shelf(freq: f64, gain_db: f64, shelf_slope: f64) -> Self {
        Self {
            filter_type: FilterType::LowShelf,
            freq,
            gain_db,
            q: 0.707,
            shelf_slope,
        }
    }

    pub fn high_shelf(freq: f64, gain_db: f64, shelf_slope: f64) -> Self {
        Self {
            filter_type: FilterType::HighShelf,
            freq,
            gain_db,
            q: 0.707,
            shelf_slope,
        }
    }

    pub fn clamp_valid(&mut self, fs: f64) {
        self.freq = self.freq.clamp(5.0, fs * 0.45);
        self.gain_db = self.gain_db.clamp(-30.0, 30.0);
        self.q = self.q.clamp(0.05, 50.0);
        self.shelf_slope = self.shelf_slope.clamp(0.1, 2.0);
    }
}

pub fn tilt_pair(center: f64, gain_db: f64) -> [FilterParams; 2] {
    [
        FilterParams::low_shelf(center, gain_db / 2.0, DEFAULT_SHELF_SLOPE),
        FilterParams::high_shelf(center, -gain_db / 2.0, DEFAULT_SHELF_SLOPE),
    ]
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BiquadCoeffs {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
}

impl BiquadCoeffs {
    pub fn identity() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
        }
    }

    pub fn magnitude_db(&self, freq: f64, fs: f64) -> f64 {
        let w = 2.0 * PI * freq / fs;
        let (c1, s1) = (w.cos(), w.sin());
        let (c2, s2) = ((2.0 * w).cos(), (2.0 * w).sin());
        let num_re = self.b0 + self.b1 * c1 + self.b2 * c2;
        let num_im = -(self.b1 * s1 + self.b2 * s2);
        let den_re = 1.0 + self.a1 * c1 + self.a2 * c2;
        let den_im = -(self.a1 * s1 + self.a2 * s2);
        let num2 = num_re * num_re + num_im * num_im;
        let den2 = den_re * den_re + den_im * den_im;
        10.0 * (num2 / den2).log10()
    }
}

pub fn compute_coeffs(p: &FilterParams, fs: f64) -> BiquadCoeffs {
    let w0 = 2.0 * PI * p.freq.clamp(1.0, fs * 0.4999) / fs;
    let (sin_w0, cos_w0) = (w0.sin(), w0.cos());
    let amp = 10f64.powf(p.gain_db / 40.0);

    let (b0, b1, b2, a0, a1, a2) = match p.filter_type {
        FilterType::Peak => {
            let alpha = sin_w0 / (2.0 * p.q.max(1e-3));
            (
                1.0 + alpha * amp,
                -2.0 * cos_w0,
                1.0 - alpha * amp,
                1.0 + alpha / amp,
                -2.0 * cos_w0,
                1.0 - alpha / amp,
            )
        }
        FilterType::LowShelf | FilterType::HighShelf => {
            let s = p.shelf_slope.clamp(0.05, 2.0);
            let radicand = ((amp + 1.0 / amp) * (1.0 / s - 1.0) + 2.0).max(1e-9);
            let alpha = sin_w0 / 2.0 * radicand.sqrt();
            let t = 2.0 * amp.sqrt() * alpha;
            if p.filter_type == FilterType::LowShelf {
                (
                    amp * ((amp + 1.0) - (amp - 1.0) * cos_w0 + t),
                    2.0 * amp * ((amp - 1.0) - (amp + 1.0) * cos_w0),
                    amp * ((amp + 1.0) - (amp - 1.0) * cos_w0 - t),
                    (amp + 1.0) + (amp - 1.0) * cos_w0 + t,
                    -2.0 * ((amp - 1.0) + (amp + 1.0) * cos_w0),
                    (amp + 1.0) + (amp - 1.0) * cos_w0 - t,
                )
            } else {
                (
                    amp * ((amp + 1.0) + (amp - 1.0) * cos_w0 + t),
                    -2.0 * amp * ((amp - 1.0) + (amp + 1.0) * cos_w0),
                    amp * ((amp + 1.0) + (amp - 1.0) * cos_w0 - t),
                    (amp + 1.0) - (amp - 1.0) * cos_w0 + t,
                    2.0 * ((amp - 1.0) - (amp + 1.0) * cos_w0),
                    (amp + 1.0) - (amp - 1.0) * cos_w0 - t,
                )
            }
        }
    };

    BiquadCoeffs {
        b0: b0 / a0,
        b1: b1 / a0,
        b2: b2 / a0,
        a1: a1 / a0,
        a2: a2 / a0,
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct BiquadState {
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
}

impl BiquadState {
    #[inline]
    pub fn process(&mut self, x: f64, c: &BiquadCoeffs) -> f64 {
        let y = c.b0 * x + c.b1 * self.x1 + c.b2 * self.x2 - c.a1 * self.y1 - c.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
}

pub struct SmoothedFilter {
    coeffs: BiquadCoeffs,
    state_l: BiquadState,
    state_r: BiquadState,
    old: Option<(BiquadCoeffs, BiquadState, BiquadState)>,
    ramp_len: f64,
    ramp_pos: usize,
}

impl SmoothedFilter {
    pub fn new(p: &FilterParams, fs: f64) -> Self {
        Self {
            coeffs: compute_coeffs(p, fs),
            state_l: BiquadState::default(),
            state_r: BiquadState::default(),
            old: None,
            ramp_len: (0.010 * fs).max(32.0),
            ramp_pos: 0,
        }
    }

    pub fn set_params(&mut self, p: &FilterParams, fs: f64) {
        let target = compute_coeffs(p, fs);
        if target == self.coeffs && self.old.is_none() {
            return;
        }
        if self.old.is_none() {
            self.old = Some((self.coeffs, self.state_l, self.state_r));
            self.state_l = BiquadState::default();
            self.state_r = BiquadState::default();
            self.ramp_pos = 0;
        }
        self.coeffs = target;
    }

    #[inline]
    pub fn process(&mut self, l: f64, r: f64) -> (f64, f64) {
        let ml = self.state_l.process(l, &self.coeffs);
        let mr = self.state_r.process(r, &self.coeffs);
        match &mut self.old {
            Some((oc, osl, osr)) => {
                let ol = osl.process(l, oc);
                let orr = osr.process(r, oc);
                self.ramp_pos += 1;
                let t = (self.ramp_pos as f64 / self.ramp_len).min(1.0);
                if t >= 1.0 {
                    self.old = None;
                }
                (ol + (ml - ol) * t, orr + (mr - orr) * t)
            }
            None => (ml, mr),
        }
    }

    pub fn is_settled(&self) -> bool {
        self.old.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FS: f64 = 96_000.0;

    fn coeffs(p: FilterParams) -> BiquadCoeffs {
        compute_coeffs(&p, FS)
    }

    #[test]
    fn peak_gain_at_center() {
        let c = coeffs(FilterParams::peak(1000.0, 6.0, 1.0));
        assert!((c.magnitude_db(1000.0, FS) - 6.0).abs() < 0.01);
        assert!(c.magnitude_db(20.0, FS).abs() < 0.1);
        assert!(c.magnitude_db(40_000.0, FS).abs() < 0.3);
    }

    #[test]
    fn peak_negative_gain() {
        let c = coeffs(FilterParams::peak(250.0, -9.5, 2.0));
        assert!((c.magnitude_db(250.0, FS) + 9.5).abs() < 0.01);
    }

    #[test]
    fn shelf_asymptotes() {
        let ls = coeffs(FilterParams::low_shelf(200.0, 6.0, DEFAULT_SHELF_SLOPE));
        assert!((ls.magnitude_db(10.0, FS) - 6.0).abs() < 0.01);
        assert!(ls.magnitude_db(40_000.0, FS).abs() < 0.1);

        let hs = coeffs(FilterParams::high_shelf(8000.0, -4.0, DEFAULT_SHELF_SLOPE));
        assert!((hs.magnitude_db(40_000.0, FS) + 4.0).abs() < 0.01);
        assert!(hs.magnitude_db(50.0, FS).abs() < 0.1);
    }

    #[test]
    fn zero_gain_is_unity() {
        for p in [
            FilterParams::peak(500.0, 0.0, 1.0),
            FilterParams::low_shelf(500.0, 0.0, DEFAULT_SHELF_SLOPE),
            FilterParams::high_shelf(500.0, 0.0, DEFAULT_SHELF_SLOPE),
        ] {
            let c = coeffs(p);
            for f in [31.25, 125.0, 500.0, 2000.0, 16_000.0] {
                assert!(c.magnitude_db(f, FS).abs() < 1e-9, "{p:?} @ {f}");
            }
        }
    }

    #[test]
    fn tilt_tilts_spectrum() {
        let [lo, hi] = tilt_pair(1000.0, 6.0);
        let cl = coeffs(lo);
        let ch = coeffs(hi);
        let total = |f: f64| cl.magnitude_db(f, FS) + ch.magnitude_db(f, FS);
        assert!((total(30.0) - 3.0).abs() < 0.05);
        assert!((total(30_000.0) + 3.0).abs() < 0.05);
        assert!(total(1000.0).abs() < 0.05);
    }

    fn sine(fs: f64, freq: f64, n: usize) -> Vec<f64> {
        (0..n)
            .map(|i| (2.0 * PI * freq * i as f64 / fs).sin())
            .collect()
    }

    fn max_step(xs: &[f64]) -> f64 {
        xs.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f64::max)
    }

    #[test]
    fn param_change_is_click_free() {
        let fs = 48_000.0;
        let n = 4096;
        let up = FilterParams::low_shelf(1000.0, 12.0, DEFAULT_SHELF_SLOPE);
        let down = FilterParams::low_shelf(1000.0, -12.0, DEFAULT_SHELF_SLOPE);

        let mut smooth = SmoothedFilter::new(&up, fs);
        let mut abrupt_c = compute_coeffs(&up, fs);
        let abrupt_target = compute_coeffs(&down, fs);
        let mut abrupt_s = BiquadState::default();

        let mut out_smooth = Vec::with_capacity(n);
        let mut out_abrupt = Vec::with_capacity(n);
        for i in 0..n {
            if i == 2048 {
                smooth.set_params(&down, fs);
                abrupt_c = abrupt_target;
            }
            let (y, _) = smooth.process(1.0, 1.0);
            out_smooth.push(y);
            out_abrupt.push(abrupt_s.process(1.0, &abrupt_c));
        }

        // skip the initial step-response transient of the filter itself
        let smooth_step = max_step(&out_smooth[1024..]);
        let abrupt_step = max_step(&out_abrupt[1024..]);
        assert!(smooth_step < 0.05, "smooth {smooth_step}");
        assert!(abrupt_step > 0.1, "abrupt {abrupt_step}");
        assert!(
            smooth_step < abrupt_step * 0.25,
            "smooth {smooth_step} vs abrupt {abrupt_step}"
        );
    }

    #[test]
    fn smoothed_filter_converges_to_target() {
        let fs = 48_000.0;
        let target = FilterParams::peak(1000.0, 6.0, 1.0);
        let mut f = SmoothedFilter::new(&FilterParams::peak(1000.0, 0.0, 1.0), fs);
        f.set_params(&target, fs);
        let sig = sine(fs, 1000.0, 8192);
        let mut last_amp = 0.0f64;
        for (i, &x) in sig.iter().enumerate() {
            let (y, _) = f.process(x, x);
            if i > 4096 {
                last_amp = last_amp.max(y.abs());
            }
        }
        assert!(f.is_settled());
        let expected = 10f64.powf(6.0 / 20.0);
        assert!((last_amp - expected).abs() < 0.05 * expected);
    }
}
