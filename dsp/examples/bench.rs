use std::time::Instant;
use wibeeq_dsp::{EqChain, FilterParams, StereoConvolver, DEFAULT_SHELF_SLOPE};

fn main() {
    let fs = 48_000.0;
    let block = 480; // 10 ms @ 48 kHz
    let blocks = 1000; // 10 seconds of audio
    let budget = blocks as f64 * block as f64 / fs;

    let mut chain = EqChain::new(fs);
    chain.set_preamp_db(-3.0);
    for i in 0..20 {
        let f = 31.25 * 2f64.powi(i / 2);
        chain.add_band(FilterParams::peak(f, 3.0, 1.4));
    }
    chain.add_band(FilterParams::low_shelf(105.0, -4.0, DEFAULT_SHELF_SLOPE));
    chain.add_band(FilterParams::high_shelf(9_000.0, 2.0, DEFAULT_SHELF_SLOPE));

    let mut l = vec![0.3f64; block];
    let mut r = vec![0.3f64; block];
    let t0 = Instant::now();
    for _ in 0..blocks {
        chain.process(&mut l, &mut r);
    }
    let eq_time = t0.elapsed().as_secs_f64();
    println!(
        "EqChain 22 bands: {budget:.2}s audio in {eq_time:.3}s => {:.1}x realtime",
        budget / eq_time
    );

    let ir: Vec<f64> = (0..96_000)
        .map(|i| (-i as f64 / 30_000.0).exp() * (i as f64 * 0.01).sin())
        .collect();
    let mut conv = StereoConvolver::new(&ir, &ir, 1024);
    let in_l = vec![0.1f64; block];
    let in_r = vec![0.1f64; block];
    let mut out_l = vec![0.0f64; block];
    let mut out_r = vec![0.0f64; block];
    let t0 = Instant::now();
    for _ in 0..blocks {
        conv.process(&in_l, &in_r, &mut out_l, &mut out_r);
    }
    let conv_time = t0.elapsed().as_secs_f64();
    println!(
        "Convolver 2s IR ({} partitions): {budget:.2}s audio in {conv_time:.3}s => {:.1}x realtime",
        ir.len().div_ceil(1024),
        budget / conv_time
    );
}
