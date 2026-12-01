use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Sense, Stroke};
use wibeeq_dsp::biquad::BiquadCoeffs;
use wibeeq_dsp::{compute_coeffs, Band, BandKind, Preset};

pub const F_MIN: f64 = 20.0;
pub const F_MAX: f64 = 20_000.0;
pub const DB_RANGE: f64 = 20.0;

struct Mapping {
    rect: Rect,
}

impl Mapping {
    fn freq_to_x(&self, f: f64) -> f32 {
        let t = (f.clamp(F_MIN, F_MAX) / F_MIN).log10() / (F_MAX / F_MIN).log10();
        self.rect.left() + t as f32 * self.rect.width()
    }
    fn x_to_freq(&self, x: f32) -> f64 {
        let t = ((x - self.rect.left()) / self.rect.width().max(1.0)).clamp(0.0, 1.0) as f64;
        F_MIN * (F_MAX / F_MIN).powf(t)
    }
    fn db_to_y(&self, db: f64) -> f32 {
        let t = ((db.clamp(-DB_RANGE, DB_RANGE) + DB_RANGE) / (2.0 * DB_RANGE)) as f32;
        self.rect.bottom() - t * self.rect.height()
    }
    fn y_to_db(&self, y: f32) -> f64 {
        let t = ((self.rect.bottom() - y) / self.rect.height().max(1.0)).clamp(0.0, 1.0) as f64;
        t * 2.0 * DB_RANGE - DB_RANGE
    }
}

fn band_color(i: usize, kind: BandKind) -> Color32 {
    match kind {
        BandKind::Peak => {
            const PALETTE: [Color32; 6] = [
                Color32::from_rgb(255, 170, 70),
                Color32::from_rgb(120, 220, 130),
                Color32::from_rgb(230, 120, 230),
                Color32::from_rgb(100, 200, 255),
                Color32::from_rgb(255, 120, 120),
                Color32::from_rgb(210, 220, 100),
            ];
            PALETTE[i % PALETTE.len()]
        }
        BandKind::LowShelf => Color32::from_rgb(90, 200, 190),
        BandKind::HighShelf => Color32::from_rgb(250, 150, 100),
    }
}

fn hit_band(m: &Mapping, preset: &Preset, p: Pos2) -> Option<usize> {
    preset
        .bands
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let pos = Pos2::new(m.freq_to_x(b.freq), m.db_to_y(b.gain_db));
            (i, pos.distance(p))
        })
        .filter(|(_, d)| *d < 14.0)
        .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(i, _)| i)
}

/// Draws the interactive EQ graph. Returns true if the preset was modified.
pub fn eq_graph(ui: &mut egui::Ui, preset: &mut Preset, selected: &mut Option<usize>, fs: f64) -> bool {
    let desired = ui.available_size_before_wrap();
    let (rect, response) = ui.allocate_exact_size(desired, Sense::click_and_drag());
    let m = Mapping { rect };
    let painter = ui.painter_at(rect);
    let visuals = ui.visuals().clone();

    painter.rect_filled(rect, 0, visuals.extreme_bg_color);

    let grid = Stroke::new(1.0, visuals.faint_bg_color);
    let text_col = visuals.weak_text_color();
    let font = FontId::proportional(11.0);
    for &f in &[20.0, 50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0, 10000.0, 20000.0] {
        let x = m.freq_to_x(f);
        painter.line_segment([Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())], grid);
        let label = if f >= 1000.0 {
            format!("{}k", f as u32 / 1000)
        } else {
            format!("{}", f as u32)
        };
        painter.text(
            Pos2::new(x + 3.0, rect.bottom() - 3.0),
            Align2::LEFT_BOTTOM,
            label,
            font.clone(),
            text_col,
        );
    }
    for db in (-15..=15).step_by(5) {
        let y = m.db_to_y(db as f64);
        let stroke = if db == 0 {
            Stroke::new(1.0, text_col.gamma_multiply(0.6))
        } else {
            grid
        };
        painter.line_segment([Pos2::new(rect.left(), y), Pos2::new(rect.right(), y)], stroke);
        painter.text(
            Pos2::new(rect.left() + 4.0, y - 2.0),
            Align2::LEFT_TOP,
            format!("{db:+}"),
            font.clone(),
            text_col,
        );
    }

    let coeffs: Vec<Option<BiquadCoeffs>> = preset
        .bands
        .iter()
        .map(|b| {
            if b.enabled {
                Some(compute_coeffs(&b.params(), fs))
            } else {
                None
            }
        })
        .collect();

    let steps = (rect.width() as usize / 2).max(2);
    for (i, c) in coeffs.iter().enumerate() {
        if let Some(c) = c {
            let color = band_color(i, preset.bands[i].kind).gamma_multiply(0.4);
            let pts: Vec<Pos2> = (0..=steps)
                .map(|s| {
                    let x = rect.left() + s as f32 * rect.width() / steps as f32;
                    Pos2::new(x, m.db_to_y(c.magnitude_db(m.x_to_freq(x), fs)))
                })
                .collect();
            painter.add(egui::Shape::line(pts, Stroke::new(1.0, color)));
        }
    }

    let total: Vec<Pos2> = (0..=steps)
        .map(|s| {
            let x = rect.left() + s as f32 * rect.width() / steps as f32;
            let f = m.x_to_freq(x);
            let db: f64 = coeffs
                .iter()
                .filter_map(|c| c.as_ref())
                .map(|c| c.magnitude_db(f, fs))
                .sum();
            Pos2::new(x, m.db_to_y(db))
        })
        .collect();
    painter.add(egui::Shape::line(
        total,
        Stroke::new(2.5, Color32::from_rgb(120, 205, 255)),
    ));

    for (i, b) in preset.bands.iter().enumerate() {
        let pos = Pos2::new(m.freq_to_x(b.freq), m.db_to_y(b.gain_db));
        let is_sel = *selected == Some(i);
        let col = if b.enabled {
            band_color(i, b.kind)
        } else {
            visuals.weak_text_color()
        };
        let radius = if is_sel { 8.0 } else { 6.0 };
        painter.circle_filled(pos, radius, col);
        painter.circle_stroke(pos, radius, Stroke::new(1.5, Color32::WHITE.gamma_multiply(0.75)));
        if is_sel {
            let label = format!("{:.0} Hz  {:+.1} dB", b.freq, b.gain_db);
            painter.text(
                pos + egui::Vec2::new(0.0, -14.0),
                Align2::CENTER_BOTTOM,
                label,
                FontId::proportional(12.0),
                Color32::WHITE,
            );
        }
    }

    let mut changed = false;

    if response.drag_started()
        && let Some(p) = ui.input(|i| i.pointer.press_origin())
    {
        *selected = hit_band(&m, preset, p);
    }
    if response.dragged()
        && let (Some(p), Some(idx)) = (response.interact_pointer_pos(), *selected)
        && let Some(b) = preset.bands.get_mut(idx)
    {
        b.freq = m.x_to_freq(p.x).clamp(F_MIN, F_MAX);
        b.gain_db = m.y_to_db(p.y).clamp(-30.0, 30.0);
        changed = true;
    }
    if response.clicked()
        && let Some(p) = response.interact_pointer_pos()
    {
        if let Some(idx) = hit_band(&m, preset, p) {
            *selected = Some(idx);
        } else {
            let band = Band::peak(
                m.x_to_freq(p.x).clamp(F_MIN, F_MAX),
                m.y_to_db(p.y).clamp(-30.0, 30.0),
                1.0,
            );
            preset.bands.push(band);
            *selected = Some(preset.bands.len() - 1);
            changed = true;
        }
    }
    if response.secondary_clicked()
        && let Some(p) = response.interact_pointer_pos()
        && let Some(idx) = hit_band(&m, preset, p)
    {
        preset.bands.remove(idx);
        *selected = None;
        changed = true;
    }

    let scroll = ui.input(|i| i.smooth_scroll_delta.y);
    if response.hovered() && scroll.abs() > 0.5 {
        let hovered = ui
            .input(|i| i.pointer.hover_pos())
            .and_then(|p| hit_band(&m, preset, p));
        let idx = hovered.or(*selected);
        if let Some(b) = idx.and_then(|i| preset.bands.get_mut(i)) {
            let factor = 1.0 + (scroll * 0.002).clamp(-0.3, 0.3);
            match b.kind {
                BandKind::Peak => b.q = (b.q * factor as f64).clamp(0.1, 30.0),
                _ => b.shelf_slope = (b.shelf_slope * factor as f64).clamp(0.1, 2.0),
            }
            changed = true;
        }
    }

    changed
}
