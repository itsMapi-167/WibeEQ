use serde::{Deserialize, Serialize};

use crate::biquad::{FilterParams, DEFAULT_SHELF_SLOPE};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum BandKind {
    Peak,
    LowShelf,
    HighShelf,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct Band {
    pub kind: BandKind,
    pub freq: f64,
    pub gain_db: f64,
    pub q: f64,
    pub shelf_slope: f64,
    pub enabled: bool,
}

impl Band {
    pub fn peak(freq: f64, gain_db: f64, q: f64) -> Self {
        Self {
            kind: BandKind::Peak,
            freq,
            gain_db,
            q,
            shelf_slope: DEFAULT_SHELF_SLOPE,
            enabled: true,
        }
    }

    pub fn low_shelf(freq: f64, gain_db: f64) -> Self {
        Self {
            kind: BandKind::LowShelf,
            freq,
            gain_db,
            q: 0.707,
            shelf_slope: DEFAULT_SHELF_SLOPE,
            enabled: true,
        }
    }

    pub fn high_shelf(freq: f64, gain_db: f64) -> Self {
        Self {
            kind: BandKind::HighShelf,
            freq,
            gain_db,
            q: 0.707,
            shelf_slope: DEFAULT_SHELF_SLOPE,
            enabled: true,
        }
    }

    pub fn params(&self) -> FilterParams {
        match self.kind {
            BandKind::Peak => FilterParams::peak(self.freq, self.gain_db, self.q),
            BandKind::LowShelf => FilterParams::low_shelf(self.freq, self.gain_db, self.shelf_slope),
            BandKind::HighShelf => FilterParams::high_shelf(self.freq, self.gain_db, self.shelf_slope),
        }
    }

    pub fn params_or_unity(&self) -> FilterParams {
        let mut p = self.params();
        if !self.enabled {
            p.gain_db = 0.0;
        }
        p
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Preset {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub preamp_db: f64,
    #[serde(default)]
    pub bands: Vec<Band>,
    #[serde(default)]
    pub ir_path: Option<String>,
    #[serde(default)]
    pub ir_enabled: bool,
    /// Системный bypass (для APO): true — звук бит-в-бит без обработки.
    #[serde(default)]
    pub bypass: bool,
}

fn fmt_num(v: f64) -> String {
    let s = format!("{v:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

impl Preset {
    pub fn export_apo(&self) -> String {
        let mut s = String::from("# WibeEQ preset\n");
        if self.preamp_db.abs() > 1e-9 {
            s.push_str(&format!("Preamp: {} dB\n", fmt_num(self.preamp_db)));
        }
        self.export_filters(&mut s);
        s
    }

    pub fn export_autoeq(&self) -> String {
        let mut s = format!("Preamp: {} dB\n", fmt_num(self.preamp_db));
        self.export_filters(&mut s);
        s
    }

    fn export_filters(&self, s: &mut String) {
        for (i, b) in self.bands.iter().enumerate() {
            let on = if b.enabled { "ON" } else { "OFF" };
            let kind = match b.kind {
                BandKind::Peak => format!(
                    "PK Fc {} Hz Gain {} dB Q {}",
                    fmt_num(b.freq),
                    fmt_num(b.gain_db),
                    fmt_num(b.q)
                ),
                BandKind::LowShelf => {
                    format!("LSC Fc {} Hz Gain {} dB", fmt_num(b.freq), fmt_num(b.gain_db))
                }
                BandKind::HighShelf => {
                    format!("HSC Fc {} Hz Gain {} dB", fmt_num(b.freq), fmt_num(b.gain_db))
                }
            };
            s.push_str(&format!("Filter {}: {} {kind}\n", i + 1, on));
        }
    }

    pub fn import_text(text: &str) -> Result<Preset, String> {
        let mut preset = Preset::default();
        let mut found = false;
        for line in text.lines() {
            let lower = line.trim().to_lowercase();
            if lower.is_empty() || lower.starts_with('#') || lower.starts_with(';') {
                continue;
            }
            if lower.starts_with("preamp") {
                if let Some(v) = number_after(&lower, "preamp") {
                    preset.preamp_db = v;
                    found = true;
                }
                continue;
            }
            if !lower.starts_with("filter") {
                continue;
            }
            found = true;
            let enabled = !lower.contains(" off ") && !lower.ends_with(" off");
            let kind = if lower.contains("lsc") || lower.contains("lowshelf") || lower.contains("low shelf") {
                BandKind::LowShelf
            } else if lower.contains("hsc") || lower.contains("highshelf") || lower.contains("high shelf") {
                BandKind::HighShelf
            } else {
                BandKind::Peak
            };
            let freq = number_after(&lower, "fc").ok_or_else(|| format!("no Fc in line: {line}"))?;
            let gain = number_after(&lower, "gain").unwrap_or(0.0);
            let q = number_after(&lower, "q").unwrap_or(1.0);
            let band = match kind {
                BandKind::Peak => Band::peak(freq, gain, q),
                BandKind::LowShelf => Band::low_shelf(freq, gain),
                BandKind::HighShelf => Band::high_shelf(freq, gain),
            };
            preset.bands.push(Band { enabled, ..band });
        }
        if !found {
            return Err("no Filter/Preamp lines found".into());
        }
        Ok(preset)
    }
}

fn number_after(line: &str, key: &str) -> Option<f64> {
    let toks: Vec<&str> = line.split_whitespace().collect();
    for (i, t) in toks.iter().enumerate() {
        let tt = t.trim_matches(|c: char| !c.is_alphanumeric());
        if tt.eq_ignore_ascii_case(key) {
            for nt in &toks[i + 1..] {
                let nt = nt.trim_matches(',');
                if let Ok(v) = nt.parse::<f64>() {
                    return Some(v);
                }
            }
            return None;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_apo_config() {
        let text = "\
# comment
Preamp: -6.5 dB
Filter 1: ON PK Fc 30 Hz Gain -6.9 dB Q 1.94
Filter 2: OFF LSC Fc 105 Hz Gain 3.2 dB
Filter 3: ON HSC Fc 9000 Hz Gain 2.5 dB
Channel: L R
";
        let p = Preset::import_text(text).unwrap();
        assert_eq!(p.preamp_db, -6.5);
        assert_eq!(p.bands.len(), 3);
        assert_eq!(p.bands[0].kind, BandKind::Peak);
        assert!((p.bands[0].freq - 30.0).abs() < 1e-9);
        assert!((p.bands[0].gain_db + 6.9).abs() < 1e-9);
        assert!((p.bands[0].q - 1.94).abs() < 1e-9);
        assert!(p.bands[0].enabled);
        assert_eq!(p.bands[1].kind, BandKind::LowShelf);
        assert!(!p.bands[1].enabled);
        assert_eq!(p.bands[2].kind, BandKind::HighShelf);
        assert!((p.bands[2].freq - 9000.0).abs() < 1e-9);
    }

    #[test]
    fn parses_autoeq_csv() {
        let text = "Filter 1: ON PK Fc 20 Hz Gain -6.9 dB Q 1.94\nFilter 2: ON PK Fc 2100 Hz Gain 3.5 dB Q 2.00\n";
        let p = Preset::import_text(text).unwrap();
        assert_eq!(p.bands.len(), 2);
        assert!((p.bands[1].freq - 2100.0).abs() < 1e-9);
        assert!((p.bands[1].q - 2.0).abs() < 1e-9);
    }

    #[test]
    fn rejects_garbage() {
        assert!(Preset::import_text("hello world\nfoo: bar\n").is_err());
    }

    #[test]
    fn export_import_roundtrip() {
        let p = Preset {
            name: "test".into(),
            preamp_db: -3.5,
            bands: vec![
                Band::peak(31.5, -6.25, 1.4),
                Band::low_shelf(105.0, 2.5),
                Band::high_shelf(9000.0, -1.75),
                Band {
                    enabled: false,
                    ..Band::peak(1000.0, 3.0, 2.5)
                },
            ],
            ir_path: None,
            ir_enabled: false,
            bypass: false,
        };
        let text = p.export_apo();
        let q = Preset::import_text(&text).unwrap();
        assert!((q.preamp_db - p.preamp_db).abs() < 1e-9);
        assert_eq!(q.bands.len(), p.bands.len());
        for (a, b) in p.bands.iter().zip(&q.bands) {
            assert_eq!(a.kind, b.kind);
            assert_eq!(a.enabled, b.enabled);
            assert!((a.freq - b.freq).abs() < 0.01);
            assert!((a.gain_db - b.gain_db).abs() < 0.01);
            if a.kind == BandKind::Peak {
                assert!((a.q - b.q).abs() < 0.01);
            }
        }
        let autoeq = p.export_autoeq();
        assert!(autoeq.starts_with("Preamp: -3.5 dB"));
        let q2 = Preset::import_text(&autoeq).unwrap();
        assert_eq!(q2.bands.len(), 4);
    }
}
