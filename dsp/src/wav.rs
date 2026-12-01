use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

pub struct WavFile {
    pub sample_rate: u32,
    pub channels: u16,
    pub interleaved: Vec<f64>,
}

impl WavFile {
    pub fn frames(&self) -> usize {
        self.interleaved.len() / self.channels.max(1) as usize
    }

    pub fn deinterleaved(&self) -> (Vec<f64>, Vec<f64>) {
        let ch = self.channels.max(1) as usize;
        let frames = self.interleaved.len() / ch;
        let mut l = Vec::with_capacity(frames);
        let mut r = Vec::with_capacity(frames);
        for f in self.interleaved.chunks_exact(ch) {
            l.push(f[0]);
            r.push(if ch >= 2 { f[1] } else { f[0] });
        }
        (l, r)
    }
}

fn u16le(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}

fn u32le(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

pub fn read_wav(path: &Path) -> Result<WavFile, String> {
    let mut data = Vec::new();
    File::open(path)
        .map_err(|e| format!("open {}: {e}", path.display()))?
        .read_to_end(&mut data)
        .map_err(|e| e.to_string())?;
    parse_wav(&data)
}

pub fn parse_wav(data: &[u8]) -> Result<WavFile, String> {
    if data.len() < 44 || &data[0..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err("not a RIFF/WAVE file".into());
    }
    let mut pos = 12usize;
    let mut format: Option<(u16, u16, u32, u16)> = None;
    let mut pcm: Option<&[u8]> = None;
    while pos + 8 <= data.len() {
        let id = &data[pos..pos + 4];
        let size = u32le(&data[pos + 4..pos + 8]) as usize;
        let body_start = pos + 8;
        let body_end = (body_start + size).min(data.len());
        let body = &data[body_start..body_end];
        match id {
            b"fmt " => {
                if body.len() < 16 {
                    return Err("fmt chunk too small".into());
                }
                let mut fmt_code = u16le(&body[0..2]);
                let channels = u16le(&body[2..4]);
                let sample_rate = u32le(&body[4..8]);
                let bits = u16le(&body[14..16]);
                if fmt_code == 0xFFFE && body.len() >= 26 {
                    fmt_code = u16le(&body[24..26]);
                }
                format = Some((fmt_code, channels, sample_rate, bits));
            }
            b"data" => pcm = Some(body),
            _ => {}
        }
        pos = body_start + size + (size & 1);
    }
    let (fmt_code, channels, sample_rate, bits) = format.ok_or("missing fmt chunk")?;
    let pcm = pcm.ok_or("missing data chunk")?;
    if channels == 0 {
        return Err("zero channels".into());
    }

    let bytes_per_sample = (bits / 8) as usize;
    if bytes_per_sample == 0 {
        return Err(format!("unsupported bit depth {bits}"));
    }
    let frames_total = pcm.len() / bytes_per_sample;
    let mut interleaved = Vec::with_capacity(frames_total);
    match (fmt_code, bits) {
        (1, 8) => {
            for &b in pcm {
                interleaved.push((b as f64 - 128.0) / 128.0);
            }
        }
        (1, 16) => {
            for c in pcm.as_chunks::<2>().0 {
                interleaved.push(i16::from_le_bytes([c[0], c[1]]) as f64 / 32768.0);
            }
        }
        (1, 24) => {
            for c in pcm.as_chunks::<3>().0 {
                let v = (c[0] as i32) | ((c[1] as i32) << 8) | ((c[2] as i32) << 16);
                let v = if v & 0x80_0000 != 0 { v - 0x100_0000 } else { v };
                interleaved.push(v as f64 / 8388608.0);
            }
        }
        (1, 32) => {
            for c in pcm.as_chunks::<4>().0 {
                interleaved.push(i32::from_le_bytes([c[0], c[1], c[2], c[3]]) as f64 / 2147483648.0);
            }
        }
        (3, 32) => {
            for c in pcm.as_chunks::<4>().0 {
                interleaved.push(f32::from_le_bytes([c[0], c[1], c[2], c[3]]) as f64);
            }
        }
        (3, 64) => {
            for c in pcm.as_chunks::<8>().0 {
                interleaved.push(f64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]));
            }
        }
        (f, b) => return Err(format!("unsupported WAV format {f}, {b} bit")),
    }
    Ok(WavFile {
        sample_rate,
        channels,
        interleaved,
    })
}

pub fn write_wav(path: &Path, sample_rate: u32, channels: u16, interleaved: &[f64]) -> Result<(), String> {
    let bytes_per_sample = 2usize;
    let data_len = interleaved.len() * bytes_per_sample;
    let block_align = channels as usize * bytes_per_sample;
    let byte_rate = sample_rate as usize * block_align;
    let mut out = Vec::with_capacity(44 + data_len);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&(16u32).to_le_bytes());
    out.extend_from_slice(&(1u16).to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(byte_rate as u32).to_le_bytes());
    out.extend_from_slice(&(block_align as u16).to_le_bytes());
    out.extend_from_slice(&((bytes_per_sample * 8) as u16).to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_len as u32).to_le_bytes());
    for &v in interleaved {
        let s = (v.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        out.extend_from_slice(&s.to_le_bytes());
    }
    let mut f = File::create(path).map_err(|e| e.to_string())?;
    f.write_all(&out).map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_pcm16() {
        let path = std::env::temp_dir().join("wibeeq_test_roundtrip.wav");
        let sr = 48_000;
        let frames = 480;
        let mut samples = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let s = 0.5 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / sr as f64).sin();
            samples.push(s);
            samples.push(s);
        }
        write_wav(&path, sr, 2, &samples).unwrap();
        let w = read_wav(&path).unwrap();
        assert_eq!(w.sample_rate, sr);
        assert_eq!(w.channels, 2);
        assert_eq!(w.interleaved.len(), samples.len());
        for (a, b) in samples.iter().zip(&w.interleaved) {
            assert!((a - b).abs() < 1e-4, "{a} vs {b}");
        }
        let (l, r) = w.deinterleaved();
        assert_eq!(l.len(), frames);
        assert_eq!(l, r);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn parses_float_wav() {
        // construct a minimal float32 WAV in memory
        let sr = 44_100u32;
        let vals: [f32; 4] = [0.25, -0.5, 0.75, -1.0];
        let data_len = 16u32;
        let mut d = Vec::new();
        d.extend_from_slice(b"RIFF");
        d.extend_from_slice(&(36 + data_len).to_le_bytes());
        d.extend_from_slice(b"WAVEfmt ");
        d.extend_from_slice(&16u32.to_le_bytes());
        d.extend_from_slice(&3u16.to_le_bytes());
        d.extend_from_slice(&2u16.to_le_bytes());
        d.extend_from_slice(&sr.to_le_bytes());
        d.extend_from_slice(&(sr * 8).to_le_bytes());
        d.extend_from_slice(&8u16.to_le_bytes());
        d.extend_from_slice(&32u16.to_le_bytes());
        d.extend_from_slice(b"data");
        d.extend_from_slice(&data_len.to_le_bytes());
        for v in vals {
            d.extend_from_slice(&v.to_le_bytes());
        }
        let w = parse_wav(&d).unwrap();
        assert_eq!(w.channels, 2);
        assert_eq!(w.frames(), 2);
        assert!((w.interleaved[0] - 0.25).abs() < 1e-6);
        assert!((w.interleaved[3] + 1.0).abs() < 1e-6);
    }
}
