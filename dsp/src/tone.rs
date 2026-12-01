use std::f64::consts::PI;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ToneMode {
    Sine { freq_hz: f64 },
    LogSweep { f0_hz: f64, f1_hz: f64, duration_s: f64 },
}

pub struct ToneGen {
    fs: f64,
    mode: ToneMode,
    amp: f64,
    phase: f64,
    time: f64,
    fade: f64,
}

impl ToneGen {
    pub fn new(fs: f64, mode: ToneMode, amp_db: f64) -> Self {
        Self {
            fs,
            mode,
            amp: 10f64.powf(amp_db / 20.0),
            phase: 0.0,
            time: 0.0,
            fade: 0.05,
        }
    }

    pub fn restart(&mut self) {
        self.phase = 0.0;
        self.time = 0.0;
    }

    pub fn set_amplitude_db(&mut self, db: f64) {
        self.amp = 10f64.powf(db.clamp(-120.0, 0.0) / 20.0);
    }

    fn envelope(&self) -> f64 {
        let fin = (self.time / self.fade).min(1.0);
        match self.mode {
            ToneMode::Sine { .. } => fin,
            ToneMode::LogSweep { duration_s, .. } => {
                let remain = duration_s - self.time;
                if remain <= 0.0 {
                    0.0
                } else {
                    fin.min((remain / self.fade).min(1.0))
                }
            }
        }
    }

    pub fn process(&mut self, out_l: &mut [f64], out_r: &mut [f64]) {
        debug_assert_eq!(out_l.len(), out_r.len());
        let dt = 1.0 / self.fs;
        for i in 0..out_l.len() {
            let freq = match self.mode {
                ToneMode::Sine { freq_hz } => freq_hz,
                ToneMode::LogSweep {
                    f0_hz,
                    f1_hz,
                    duration_s,
                } => {
                    let t = self.time.min(duration_s);
                    f0_hz * (f1_hz / f0_hz).powf(t / duration_s)
                }
            };
            self.phase += 2.0 * PI * freq * dt;
            if self.phase >= 2.0 * PI {
                self.phase -= 2.0 * PI;
            }
            let s = self.phase.sin() * self.amp * self.envelope();
            out_l[i] = s;
            out_r[i] = s;
            self.time += dt;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count_zero_crossings(xs: &[f64]) -> usize {
        xs.windows(2)
            .filter(|w| (w[0] < 0.0 && w[1] >= 0.0) || (w[0] >= 0.0 && w[1] < 0.0))
            .count()
    }

    #[test]
    fn sine_amplitude_and_frequency() {
        let fs = 48_000.0;
        let mut tone = ToneGen::new(fs, ToneMode::Sine { freq_hz: 1000.0 }, -6.0206);
        let n = fs as usize;
        let mut l = vec![0.0; n];
        let mut r = vec![0.0; n];
        tone.process(&mut l, &mut r);
        let tail = &l[n / 2..];
        let peak = tail.iter().fold(0.0f64, |m, &v| m.max(v.abs()));
        assert!((peak - 0.5).abs() < 0.01, "peak {peak}");
        let crossings = count_zero_crossings(tail);
        let expected = 1000.0 * 0.5;
        assert!((crossings as f64 / (2.0 * expected) - 1.0).abs() < 0.02);
        assert_eq!(l, r);
    }

    #[test]
    fn sweep_ends_at_f1() {
        let fs = 96_000.0;
        let mut tone = ToneGen::new(
            fs,
            ToneMode::LogSweep {
                f0_hz: 20.0,
                f1_hz: 20_000.0,
                duration_s: 2.0,
            },
            -20.0,
        );
        let n = (fs * 2.0) as usize;
        let mut l = vec![0.0; n];
        let mut r = vec![0.0; n];
        tone.process(&mut l, &mut r);
        let seg = &l[n - (0.10 * fs) as usize..n - (0.06 * fs) as usize];
        let crossings = count_zero_crossings(seg);
        let seconds = seg.len() as f64 / fs;
        let freq = crossings as f64 / (2.0 * seconds);
        assert!(freq > 13_000.0 && freq < 18_000.0, "freq {freq}");
        let mut tail_l = vec![9.0; 64];
        let mut tail_r = vec![9.0; 64];
        tone.process(&mut tail_l, &mut tail_r);
        assert!(
            tail_l.iter().all(|&v| v.abs() < 1e-3),
            "silence after sweep end"
        );
    }
}
