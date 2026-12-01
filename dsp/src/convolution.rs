use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};
use std::sync::Arc;

pub struct StereoConvolver {
    part_size: usize,
    fft_size: usize,
    parts_l: Vec<Vec<Complex<f64>>>,
    parts_r: Vec<Vec<Complex<f64>>>,
    fft: Arc<dyn Fft<f64>>,
    ifft: Arc<dyn Fft<f64>>,
    in_fifo_l: Vec<f64>,
    in_fifo_r: Vec<f64>,
    in_head: usize,
    out_fifo_l: Vec<f64>,
    out_fifo_r: Vec<f64>,
    out_head: usize,
    hist_l: Vec<Vec<Complex<f64>>>,
    hist_r: Vec<Vec<Complex<f64>>>,
    hist_pos: usize,
    acc_l: Vec<Complex<f64>>,
    acc_r: Vec<Complex<f64>>,
    prod: Vec<Complex<f64>>,
    carry_l: Vec<f64>,
    carry_r: Vec<f64>,
    next_l: Vec<f64>,
    next_r: Vec<f64>,
    inv_scale: f64,
}

impl StereoConvolver {
    pub fn new(ir_l: &[f64], ir_r: &[f64], part_size: usize) -> Self {
        assert!(part_size >= 16 && part_size.is_power_of_two());
        assert_eq!(ir_l.len(), ir_r.len());
        assert!(!ir_l.is_empty());
        let fft_size = part_size * 2;
        let mut planner = FftPlanner::<f64>::new();
        let fft = planner.plan_fft_forward(fft_size);
        let ifft = planner.plan_fft_inverse(fft_size);
        let num_parts = ir_l.len().div_ceil(part_size);
        let mut parts_l = Vec::with_capacity(num_parts);
        let mut parts_r = Vec::with_capacity(num_parts);
        let mut buf = vec![Complex::new(0.0, 0.0); fft_size];
        for p in 0..num_parts {
            let s = p * part_size;
            let e = (s + part_size).min(ir_l.len());
            for i in 0..fft_size {
                buf[i] = if s + i < e {
                    Complex::new(ir_l[s + i], 0.0)
                } else {
                    Complex::new(0.0, 0.0)
                };
            }
            fft.process(&mut buf);
            parts_l.push(buf.clone());
            for i in 0..fft_size {
                buf[i] = if s + i < e {
                    Complex::new(ir_r[s + i], 0.0)
                } else {
                    Complex::new(0.0, 0.0)
                };
            }
            fft.process(&mut buf);
            parts_r.push(buf.clone());
        }
        let z = vec![Complex::new(0.0, 0.0); fft_size];
        Self {
            part_size,
            fft_size,
            parts_l,
            parts_r,
            fft,
            ifft,
            in_fifo_l: Vec::new(),
            in_fifo_r: Vec::new(),
            in_head: 0,
            out_fifo_l: vec![0.0; part_size],
            out_fifo_r: vec![0.0; part_size],
            out_head: 0,
            hist_l: vec![z.clone(); num_parts],
            hist_r: vec![z.clone(); num_parts],
            hist_pos: 0,
            acc_l: z.clone(),
            acc_r: z.clone(),
            prod: z,
            carry_l: vec![0.0; part_size],
            carry_r: vec![0.0; part_size],
            next_l: vec![0.0; part_size],
            next_r: vec![0.0; part_size],
            inv_scale: 1.0 / fft_size as f64,
        }
    }

    pub fn part_size(&self) -> usize {
        self.part_size
    }

    pub fn latency_samples(&self) -> usize {
        self.part_size
    }

    pub fn reset(&mut self) {
        self.in_fifo_l.clear();
        self.in_fifo_r.clear();
        self.in_head = 0;
        self.out_fifo_l = vec![0.0; self.part_size];
        self.out_fifo_r = vec![0.0; self.part_size];
        self.out_head = 0;
        self.hist_pos = 0;
        for buf in self.hist_l.iter_mut().chain(self.hist_r.iter_mut()) {
            buf.iter_mut().for_each(|v| *v = Complex::new(0.0, 0.0));
        }
        self.carry_l.iter_mut().for_each(|v| *v = 0.0);
        self.carry_r.iter_mut().for_each(|v| *v = 0.0);
    }

    pub fn process(&mut self, in_l: &[f64], in_r: &[f64], out_l: &mut [f64], out_r: &mut [f64]) {
        debug_assert_eq!(in_l.len(), in_r.len());
        debug_assert_eq!(in_l.len(), out_l.len());
        debug_assert_eq!(in_l.len(), out_r.len());
        self.in_fifo_l.extend_from_slice(in_l);
        self.in_fifo_r.extend_from_slice(in_r);
        while self.in_fifo_l.len() - self.in_head >= self.part_size {
            self.process_partition();
        }
        let n = out_l.len();
        for i in 0..n {
            let idx = self.out_head + i;
            out_l[i] = if idx < self.out_fifo_l.len() {
                self.out_fifo_l[idx]
            } else {
                0.0
            };
            out_r[i] = if idx < self.out_fifo_r.len() {
                self.out_fifo_r[idx]
            } else {
                0.0
            };
        }
        self.out_head += n;
        if self.out_head > 0 && self.out_head * 2 > self.out_fifo_l.len() {
            let d = self.out_head.min(self.out_fifo_l.len());
            self.out_fifo_l.drain(..d);
            self.out_fifo_r.drain(..d);
            self.out_head -= d;
        }
        if self.in_head > 0 && self.in_head * 2 > self.in_fifo_l.len() {
            let d = self.in_head.min(self.in_fifo_l.len());
            self.in_fifo_l.drain(..d);
            self.in_fifo_r.drain(..d);
            self.in_head -= d;
        }
    }

    fn process_partition(&mut self) {
        let n = self.part_size;
        let fsz = self.fft_size;
        let num_parts = self.parts_l.len();
        let slot = self.hist_pos;
        for i in 0..n {
            self.hist_l[slot][i] = Complex::new(self.in_fifo_l[self.in_head + i], 0.0);
            self.hist_r[slot][i] = Complex::new(self.in_fifo_r[self.in_head + i], 0.0);
        }
        for i in n..fsz {
            self.hist_l[slot][i] = Complex::new(0.0, 0.0);
            self.hist_r[slot][i] = Complex::new(0.0, 0.0);
        }
        self.fft.process(&mut self.hist_l[slot]);
        self.fft.process(&mut self.hist_r[slot]);
        self.hist_pos = (slot + 1) % num_parts;

        for i in 0..fsz {
            self.acc_l[i] = Complex::new(0.0, 0.0);
            self.acc_r[i] = Complex::new(0.0, 0.0);
        }
        // y_n = sum_p IFFT(X_{n-p} * S_p)
        for p in 0..num_parts {
            let s = (slot + num_parts - p) % num_parts;
            for i in 0..fsz {
                self.prod[i] = self.hist_l[s][i] * self.parts_l[p][i];
                self.acc_l[i] += self.prod[i];
                self.prod[i] = self.hist_r[s][i] * self.parts_r[p][i];
                self.acc_r[i] += self.prod[i];
            }
        }
        self.ifft.process(&mut self.acc_l);
        self.ifft.process(&mut self.acc_r);

        for i in 0..n {
            let y_l = self.acc_l[i].re * self.inv_scale;
            let y_r = self.acc_r[i].re * self.inv_scale;
            self.out_fifo_l.push(self.carry_l[i] + y_l);
            self.out_fifo_r.push(self.carry_r[i] + y_r);
            self.next_l[i] = self.acc_l[n + i].re * self.inv_scale;
            self.next_r[i] = self.acc_r[n + i].re * self.inv_scale;
        }
        std::mem::swap(&mut self.carry_l, &mut self.next_l);
        std::mem::swap(&mut self.carry_r, &mut self.next_r);
        self.in_head += n;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn naive_convolve(x: &[f64], h: &[f64]) -> Vec<f64> {
        let mut y = vec![0.0; x.len() + h.len() - 1];
        for (i, &xi) in x.iter().enumerate() {
            if xi == 0.0 {
                continue;
            }
            for (j, &hj) in h.iter().enumerate() {
                y[i + j] += xi * hj;
            }
        }
        y
    }

    fn run(conv: &mut StereoConvolver, input: &[f64], total_out: usize) -> (Vec<f64>, Vec<f64>) {
        let n = conv.part_size();
        let mut out_l = Vec::with_capacity(total_out);
        let mut out_r = Vec::with_capacity(total_out);
        let mut in_l = input.to_vec();
        in_l.resize(total_out, 0.0);
        let mut buf_in_l = vec![0.0; n];
        let mut buf_in_r = vec![0.0; n];
        let mut buf_out_l = vec![0.0; n];
        let mut buf_out_r = vec![0.0; n];
        let mut pos = 0;
        while out_l.len() < total_out {
            for i in 0..n {
                buf_in_l[i] = if pos + i < in_l.len() { in_l[pos + i] } else { 0.0 };
                buf_in_r[i] = buf_in_l[i];
            }
            conv.process(&buf_in_l, &buf_in_r, &mut buf_out_l, &mut buf_out_r);
            out_l.extend_from_slice(&buf_out_l);
            out_r.extend_from_slice(&buf_out_r);
            pos += n;
        }
        out_l.truncate(total_out);
        out_r.truncate(total_out);
        (out_l, out_r)
    }
    fn pseudo_random(seed: &mut u64) -> f64 {
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((*seed >> 33) as f64 / (1u64 << 31) as f64) - 1.0
    }

    #[test]
    fn delta_ir_scales_input() {
        let mut conv = StereoConvolver::new(&[0.5], &[0.5], 1024);
        let mut input = vec![0.0; 2048];
        input[0] = 1.0;
        let (l, _) = run(&mut conv, &input, 2048);
        let d = conv.latency_samples();
        assert!((l[d] - 0.5).abs() < 1e-9, "got {}", l[d]);
        assert!(l.iter().enumerate().all(|(i, &v)| i == d || v.abs() < 1e-9));
    }

    #[test]
    fn matches_naive_convolution_multi_partition() {
        let mut seed = 42u64;
        let n = 1024;
        let ir_l: Vec<f64> = (0..2500).map(|_| pseudo_random(&mut seed)).collect();
        let ir_r: Vec<f64> = (0..2500).map(|_| pseudo_random(&mut seed)).collect();
        let input: Vec<f64> = (0..4096).map(|_| pseudo_random(&mut seed)).collect();
        let mut conv = StereoConvolver::new(&ir_l, &ir_r, n);
        let total = input.len() + ir_l.len() - 1;
        let d = conv.latency_samples();
        let (l, r) = run(&mut conv, &input, total + d);
        let ref_l = naive_convolve(&input, &ir_l);
        let ref_r = naive_convolve(&input, &ir_r);
        for i in 0..total {
            assert!((l[i + d] - ref_l[i]).abs() < 1e-9, "L mismatch at {i}");
            assert!((r[i + d] - ref_r[i]).abs() < 1e-9, "R mismatch at {i}");
        }
    }

    #[test]
    fn arbitrary_block_sizes_match() {
        let mut seed = 7u64;
        let ir: Vec<f64> = (0..600).map(|_| pseudo_random(&mut seed)).collect();
        let input: Vec<f64> = (0..3000).map(|_| pseudo_random(&mut seed)).collect();
        let reference = naive_convolve(&input, &ir);

        let mut conv = StereoConvolver::new(&ir, &ir, 512);
        let mut out = Vec::new();
        let mut pos = 0;
        let block_sizes = [100usize, 512, 37, 1024, 200, 512, 64, 900, 512, 512, 512, 512, 512, 512];
        let mut bi = 0;
        while pos < input.len() {
            let len = block_sizes[bi % block_sizes.len()].min(input.len() - pos);
            let il = &input[pos..pos + len];
            let mut ol = vec![0.0; len];
            let mut orr = vec![0.0; len];
            conv.process(il, il, &mut ol, &mut orr);
            out.extend_from_slice(&ol);
            pos += len;
            bi += 1;
        }
        let total = input.len() + ir.len() - 1;
        let d = conv.latency_samples();
        while out.len() < total + d {
            let len = (total + d - out.len()).min(512);
            let il = vec![0.0; len];
            let mut ol = vec![0.0; len];
            let mut orr = vec![0.0; len];
            conv.process(&il, &il, &mut ol, &mut orr);
            out.extend_from_slice(&ol);
        }
        for i in 0..total {
            assert!((out[i + d] - reference[i]).abs() < 1e-9, "mismatch at {i}");
        }
        assert!(out[..d].iter().all(|&v| v.abs() < 1e-12), "latency prefix not silent");
    }

    #[test]
    fn reset_clears_state() {
        let mut seed = 99u64;
        let ir: Vec<f64> = (0..300).map(|_| pseudo_random(&mut seed)).collect();
        let input: Vec<f64> = (0..2048).map(|_| pseudo_random(&mut seed)).collect();
        let mut conv = StereoConvolver::new(&ir, &ir, 256);
        let mut ol = vec![0.0; 2048];
        let mut orr = vec![0.0; 2048];
        conv.process(&input, &input, &mut ol, &mut orr);
        conv.reset();
        let zeros = vec![0.0; 2048];
        let mut ol2 = vec![9.0; 2048];
        let mut or2 = vec![9.0; 2048];
        conv.process(&zeros, &zeros, &mut ol2, &mut or2);
        assert!(ol2.iter().all(|&v| v.abs() < 1e-12));
    }
}
