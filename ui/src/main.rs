mod audio;
mod graph;

use audio::{AudioEngine, Command};
use eframe::egui;
use wibeeq_dsp::{read_wav, Band, FilterParams, Preset, ToneMode};

struct WibeEqApp {
    preset: Preset,
    selected: Option<usize>,
    engine: Option<AudioEngine>,
    engine_err: Option<String>,
    bypass: bool,
    tone_on: bool,
    tone_sweep: bool,
    tone_freq: f64,
    tone_f1: f64,
    tone_dur: f64,
    tone_amp: f64,
    file_on: bool,
    file_name: String,
    ir_name: String,
    status: String,
    sys_eq: bool,
    last_sys: Option<(f64, bool, Vec<FilterParams>)>,
    last_params: Option<(f64, bool, Vec<FilterParams>)>,
    last_conv_enabled: Option<bool>,
    last_tone: Option<(ToneMode, f64)>,
    undo: Vec<(Preset, bool)>,
    redo: Vec<(Preset, bool)>,
    prev_state: (Preset, bool),
    last_change: f64,
    last_saved: (Preset, bool, bool),
    last_save_time: f64,
}

impl WibeEqApp {
    fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        let (engine, engine_err) = match AudioEngine::start() {
            Ok(e) => (Some(e), None),
            Err(s) => (None, Some(s)),
        };
        let session = wibeeq_common::load_session().unwrap_or_default();
        let mut app = Self {
            preset: session.preset,
            selected: None,
            engine,
            engine_err,
            bypass: session.bypass,
            tone_on: false,
            tone_sweep: false,
            tone_freq: 1000.0,
            tone_f1: 20_000.0,
            tone_dur: 10.0,
            tone_amp: -20.0,
            file_on: false,
            file_name: String::new(),
            ir_name: String::new(),
            status: String::new(),
            sys_eq: session.sys_eq,
            last_sys: None,
            last_params: None,
            last_conv_enabled: None,
            last_tone: None,
            undo: Vec::new(),
            redo: Vec::new(),
            prev_state: (Preset::default(), false),
            last_change: -1.0,
            last_saved: (Preset::default(), false, false),
            last_save_time: 0.0,
        };
        app.prev_state = (app.preset.clone(), app.bypass);
        app.last_saved = (app.preset.clone(), app.bypass, app.sys_eq);
        app.restore_ir();
        app
    }

    /// Восстанавливает convolution-IR из автосохранения (если файл доступен).
    fn restore_ir(&mut self) {
        if !self.preset.ir_enabled {
            return;
        }
        let Some(path) = self.preset.ir_path.clone() else {
            self.preset.ir_enabled = false;
            return;
        };
        match read_wav(std::path::Path::new(&path)) {
            Ok(w) => {
                let (l, r) = w.deinterleaved();
                if let Some(e) = &self.engine {
                    e.send(Command::Convolution(Some((l, r, w.sample_rate))));
                }
                self.ir_name = std::path::Path::new(&path)
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
            }
            Err(_) => {
                self.preset.ir_enabled = false;
                self.preset.ir_path = None;
            }
        }
    }

    fn save_session(&self) {
        let s = wibeeq_common::SessionState {
            preset: self.preset.clone(),
            bypass: self.bypass,
            sys_eq: self.sys_eq,
        };
        let _ = wibeeq_common::save_session(&s);
    }

    /// Дебаунс-автосохранение: не чаще раза в 2 с и только при изменениях.
    fn autosave(&mut self, now: f64) {
        let cur = (self.preset.clone(), self.bypass, self.sys_eq);
        if cur != self.last_saved && now - self.last_save_time > 2.0 {
            self.save_session();
            self.last_saved = cur;
            self.last_save_time = now;
        }
    }

    /// Кадры одного жеста (drag <0.5 с) сливаются в один шаг undo.
    fn track_history(&mut self, now: f64) {
        let cur = (self.preset.clone(), self.bypass);
        if cur == self.prev_state {
            return;
        }
        if now - self.last_change > 0.5 {
            self.undo.push(self.prev_state.clone());
            if self.undo.len() > 200 {
                self.undo.remove(0);
            }
            self.redo.clear();
        }
        self.last_change = now;
        self.prev_state = cur;
    }

    fn apply_undo(&mut self) {
        let Some(s) = self.undo.pop() else {
            self.status = "Undo: история пуста".into();
            return;
        };
        self.redo.push((self.preset.clone(), self.bypass));
        self.preset = s.0;
        self.bypass = s.1;
        self.prev_state = (self.preset.clone(), self.bypass);
        self.last_change = -1.0;
        self.selected = None;
        self.last_sys = None;
        self.status = format!("Undo (осталось шагов: {})", self.undo.len());
    }

    fn apply_redo(&mut self) {
        let Some(s) = self.redo.pop() else {
            self.status = "Redo: история пуста".into();
            return;
        };
        self.undo.push((self.preset.clone(), self.bypass));
        self.preset = s.0;
        self.bypass = s.1;
        self.prev_state = (self.preset.clone(), self.bypass);
        self.last_change = -1.0;
        self.selected = None;
        self.last_sys = None;
        self.status = format!("Redo (осталось шагов: {})", self.redo.len());
    }

    fn sys_sync(&mut self) {
        let cur = (
            self.preset.preamp_db,
            self.bypass,
            self.preset.bands.iter().map(|b| b.params_or_unity()).collect::<Vec<_>>(),
        );
        if !self.sys_eq {
            self.last_sys = None;
            return;
        }
        if self.last_sys.as_ref() != Some(&cur) {
            self.last_sys = Some(cur);
            self.write_system_config(false);
        }
    }

    /// Пишет пресет в системный конфиг APO (%ProgramData%\WibeEQ\config.json) и будит монитор.
    fn write_system_config(&mut self, force_bypass: bool) {
        let mut p = self.preset.clone();
        p.bypass = self.bypass || force_bypass;
        let r = wibeeq_common::ensure_config_dir().and_then(|()| wibeeq_common::save_preset(&p));
        self.status = match r {
            Ok(()) => {
                wibeeq_common::signal_reload();
                if p.bypass {
                    "Системный EQ: записан bypass (звук без обработки)".to_owned()
                } else {
                    "Системный EQ: конфиг записан, APO применит его ≤0.5 с".to_owned()
                }
            }
            Err(e) => format!("Системный EQ: не удалось записать конфиг: {e}"),
        };
    }

    fn sync_engine(&mut self) {
        self.sys_sync();
        let Some(engine) = &self.engine else { return };

        let bands: Vec<FilterParams> = self.preset.bands.iter().map(|b| b.params_or_unity()).collect();
        let cur = (self.preset.preamp_db, self.bypass, bands);
        if self.last_params.as_ref() != Some(&cur) {
            engine.send(Command::Params {
                preamp_db: cur.0,
                bands: cur.2.clone(),
                bypass: cur.1,
            });
            self.last_params = Some(cur);
        }

        if self.last_conv_enabled != Some(self.preset.ir_enabled) {
            engine.send(Command::ConvEnabled(self.preset.ir_enabled));
            self.last_conv_enabled = Some(self.preset.ir_enabled);
        }

        let tone_cmd = if self.tone_on {
            let mode = if self.tone_sweep {
                ToneMode::LogSweep {
                    f0_hz: self.tone_freq,
                    f1_hz: self.tone_f1.max(self.tone_freq * 1.01),
                    duration_s: self.tone_dur,
                }
            } else {
                ToneMode::Sine {
                    freq_hz: self.tone_freq,
                }
            };
            Some((mode, self.tone_amp))
        } else {
            None
        };
        if self.last_tone != tone_cmd {
            engine.send(Command::Tone(tone_cmd));
            self.last_tone = tone_cmd;
        }
    }

    fn open_file(&mut self) {
        let Some(path) = rfd::FileDialog::new().add_filter("WAV", &["wav"]).pick_file() else {
            return;
        };
        match read_wav(&path) {
            Ok(w) => {
                let (l, r) = w.deinterleaved();
                let sr = w.sample_rate;
                if let Some(e) = &self.engine {
                    e.send(Command::File(Some((l, r, sr))));
                }
                self.file_on = true;
                self.file_name = path
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.status = format!("Playing: {} ({} Hz)", self.file_name, sr);
            }
            Err(e) => self.status = format!("WAV error: {e}"),
        }
    }

    fn stop_file(&mut self) {
        if let Some(e) = &self.engine {
            e.send(Command::File(None));
        }
        self.file_on = false;
        self.status = String::new();
    }

    fn load_preset(&mut self) {
        let Some(path) = rfd::FileDialog::new().add_filter("JSON", &["json"]).pick_file() else {
            return;
        };
        match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<Preset>(&text) {
                Ok(p) => {
                    self.preset = p;
                    self.selected = None;
                    self.status = format!("Preset loaded: {}", path.display());
                }
                Err(e) => self.status = format!("JSON error: {e}"),
            },
            Err(e) => self.status = format!("Read error: {e}"),
        }
    }

    fn save_preset(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("JSON", &["json"])
            .set_file_name("wibeeq-preset.json")
            .save_file()
        else {
            return;
        };
        match serde_json::to_string_pretty(&self.preset) {
            Ok(json) => match std::fs::write(&path, json) {
                Ok(()) => self.status = format!("Preset saved: {}", path.display()),
                Err(e) => self.status = format!("Write error: {e}"),
            },
            Err(e) => self.status = format!("Serialize error: {e}"),
        }
    }

    fn import_preset(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("AutoEQ / EqualizerAPO", &["txt", "csv"])
            .pick_file()
        else {
            return;
        };
        match std::fs::read_to_string(&path) {
            Ok(text) => match Preset::import_text(&text) {
                Ok(p) => {
                    self.preset = p;
                    self.selected = None;
                    self.status = format!(
                        "Imported {} bands from {}",
                        self.preset.bands.len(),
                        path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
                    );
                }
                Err(e) => self.status = format!("Import error: {e}"),
            },
            Err(e) => self.status = format!("Read error: {e}"),
        }
    }

    fn export_text(&mut self, apo: bool) {
        let (filter, name, text) = if apo {
            ("EqualizerAPO config", "wibeeq-apo.txt", self.preset.export_apo())
        } else {
            ("AutoEQ", "wibeeq-autoeq.txt", self.preset.export_autoeq())
        };
        let Some(path) = rfd::FileDialog::new()
            .add_filter(filter, &["txt"])
            .set_file_name(name)
            .save_file()
        else {
            return;
        };
        match std::fs::write(&path, text) {
            Ok(()) => self.status = format!("Exported: {}", path.display()),
            Err(e) => self.status = format!("Write error: {e}"),
        }
    }

    fn load_ir(&mut self) {
        let Some(path) = rfd::FileDialog::new().add_filter("WAV IR", &["wav"]).pick_file() else {
            return;
        };
        match read_wav(&path) {
            Ok(w) => {
                let (l, r) = w.deinterleaved();
                let frames = w.frames();
                if let Some(e) = &self.engine {
                    e.send(Command::Convolution(Some((l, r, w.sample_rate))));
                }
                self.preset.ir_enabled = true;
                self.ir_name = path
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.preset.ir_path = Some(path.display().to_string());
                self.status = format!("IR loaded: {frames} frames");
            }
            Err(e) => self.status = format!("IR error: {e}"),
        }
    }

    fn unload_ir(&mut self) {
        if let Some(e) = &self.engine {
            e.send(Command::Convolution(None));
        }
        self.preset.ir_enabled = false;
        self.preset.ir_path = None;
        self.ir_name = String::new();
        self.status = "IR unloaded".into();
    }

    fn top_panel(&mut self, root: &mut egui::Ui) {
        egui::Panel::top("toolbar").show(root, |ui| {
            ui.horizontal(|ui| {
                if ui.button("Open WAV").clicked() {
                    self.open_file();
                }
                if ui.button("Stop").clicked() {
                    self.stop_file();
                }
                if self.file_on {
                    ui.label(egui::RichText::new(&self.file_name).weak());
                }
                ui.separator();
                ui.label("Tone:");
                let was_sweep = self.tone_sweep;
                ui.selectable_value(&mut self.tone_sweep, false, "Sine");
                ui.selectable_value(&mut self.tone_sweep, true, "Sweep");
                if self.tone_sweep != was_sweep && self.tone_on {
                    self.last_tone = None;
                }
                ui.add(
                    egui::DragValue::new(&mut self.tone_freq)
                        .speed(1.0)
                        .range(10.0..=24_000.0)
                        .suffix(" Hz"),
                );
                if self.tone_sweep {
                    ui.add(
                        egui::DragValue::new(&mut self.tone_f1)
                            .speed(10.0)
                            .range(20.0..=24_000.0)
                            .suffix(" Hz"),
                    );
                    ui.add(
                        egui::DragValue::new(&mut self.tone_dur)
                            .speed(0.1)
                            .range(0.5..=120.0)
                            .suffix(" s"),
                    );
                }
                ui.add(egui::Slider::new(&mut self.tone_amp, -60.0..=0.0).text("dB"));
                let label = if self.tone_on { "Stop tone" } else { "Play tone" };
                if ui.button(label).clicked() {
                    self.tone_on = !self.tone_on;
                    if !self.tone_on {
                        self.last_tone = None;
                        if let Some(e) = &self.engine {
                            e.send(Command::Tone(None));
                        }
                    }
                }
            });
            ui.horizontal(|ui| {
                if ui.button("Load preset").clicked() {
                    self.load_preset();
                }
                if ui.button("Save preset").clicked() {
                    self.save_preset();
                }
                if ui.button("Import AutoEQ/APO").clicked() {
                    self.import_preset();
                }
                if ui.button("Export APO").clicked() {
                    self.export_text(true);
                }
                if ui.button("Export AutoEQ").clicked() {
                    self.export_text(false);
                }
                ui.separator();
                let preamp_resp = ui
                    .add(egui::Slider::new(&mut self.preset.preamp_db, -20.0..=20.0).text("Preamp dB"))
                    .on_hover_text("Двойной щелчок — сброс в 0 дБ");
                if preamp_resp.double_clicked() {
                    self.preset.preamp_db = 0.0;
                }
                ui.selectable_value(&mut self.bypass, false, "EQ ON");
                ui.selectable_value(&mut self.bypass, true, "BYPASS");
                ui.separator();
                let prev_sys = self.sys_eq;
                ui.toggle_value(&mut self.sys_eq, "Системный EQ (APO)");
                if self.sys_eq != prev_sys {
                    self.last_sys = None;
                    // при выключении записываем bypass, чтобы система не осталась с активным EQ
                    self.write_system_config(!self.sys_eq);
                }
            });
        });
    }

    fn bands_panel(&mut self, root: &mut egui::Ui) {
        egui::Panel::right("bands")
            .default_size(470.0)
            .min_size(380.0)
            .show(root, |ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Bands").strong());
                    if ui.button("+ Peak").clicked() {
                        self.preset.bands.push(Band::peak(1000.0, 0.0, 1.0));
                        self.selected = Some(self.preset.bands.len() - 1);
                    }
                    if ui.button("+ Low shelf").clicked() {
                        self.preset.bands.push(Band::low_shelf(105.0, 0.0));
                        self.selected = Some(self.preset.bands.len() - 1);
                    }
                    if ui.button("+ High shelf").clicked() {
                        self.preset.bands.push(Band::high_shelf(9000.0, 0.0));
                        self.selected = Some(self.preset.bands.len() - 1);
                    }
                    if ui.button("Clear").clicked() {
                        self.preset.bands.clear();
                        self.selected = None;
                    }
                });
                ui.separator();
                egui::ScrollArea::vertical().show(ui, |ui| {
                    let mut remove: Option<usize> = None;
                    let n = self.preset.bands.len();
                    for i in 0..n {
                        ui.horizontal(|ui| {
                            if ui
                                .selectable_label(self.selected == Some(i), format!("{:2}.", i + 1))
                                .clicked()
                            {
                                self.selected = Some(i);
                            }
                            let b = &mut self.preset.bands[i];
                            ui.checkbox(&mut b.enabled, "");
                            egui::ComboBox::from_id_salt(ui.scope_id().with(i))
                                .width(90.0)
                                .selected_text(match b.kind {
                                    wibeeq_dsp::BandKind::Peak => "Peak",
                                    wibeeq_dsp::BandKind::LowShelf => "Low shelf",
                                    wibeeq_dsp::BandKind::HighShelf => "High shelf",
                                })
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut b.kind, wibeeq_dsp::BandKind::Peak, "Peak");
                                    ui.selectable_value(
                                        &mut b.kind,
                                        wibeeq_dsp::BandKind::LowShelf,
                                        "Low shelf",
                                    );
                                    ui.selectable_value(
                                        &mut b.kind,
                                        wibeeq_dsp::BandKind::HighShelf,
                                        "High shelf",
                                    );
                                });
                            ui.add(
                                egui::DragValue::new(&mut b.freq)
                                    .speed(1.0)
                                    .range(5.0..=24_000.0)
                                    .prefix("Hz ")
                                    .fixed_decimals(1),
                            );
                            ui.add(
                                egui::DragValue::new(&mut b.gain_db)
                                    .speed(0.05)
                                    .range(-30.0..=30.0)
                                    .suffix(" dB")
                                    .fixed_decimals(2),
                            );
                            match b.kind {
                                wibeeq_dsp::BandKind::Peak => {
                                    ui.add(
                                        egui::DragValue::new(&mut b.q)
                                            .speed(0.01)
                                            .range(0.1..=30.0)
                                            .prefix("Q ")
                                            .fixed_decimals(2),
                                    );
                                }
                                _ => {
                                    ui.add(
                                        egui::DragValue::new(&mut b.shelf_slope)
                                            .speed(0.01)
                                            .range(0.1..=2.0)
                                            .prefix("S ")
                                            .fixed_decimals(2),
                                    );
                                }
                            }
                            if ui.button("x").on_hover_text("Remove band").clicked() {
                                remove = Some(i);
                            }
                        });
                    }
                    if let Some(i) = remove {
                        self.preset.bands.remove(i);
                        self.selected = None;
                    }
                });
                ui.separator();
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.preset.ir_enabled, "Convolution");
                    if ui.button("Load IR WAV").clicked() {
                        self.load_ir();
                    }
                    if !self.ir_name.is_empty() {
                        ui.label(egui::RichText::new(&self.ir_name).weak());
                        if ui.button("Unload").clicked() {
                            self.unload_ir();
                        }
                    }
                });
            });
    }
}

impl Drop for WibeEqApp {
    fn drop(&mut self) {
        self.save_session();
    }
}

impl eframe::App for WibeEqApp {
    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = root.ctx().clone();
        let now = ctx.input(|i| i.time);
        if ctx.input(|i| i.modifiers.ctrl && !i.modifiers.shift && i.key_pressed(egui::Key::Z)) {
            self.apply_undo();
        } else if ctx.input(|i| {
            i.modifiers.ctrl
                && (i.key_pressed(egui::Key::Y) || (i.modifiers.shift && i.key_pressed(egui::Key::Z)))
        }) {
            self.apply_redo();
        }
        self.track_history(now);
        self.autosave(now);

        self.top_panel(root);
        self.bands_panel(root);

        let fs = self
            .engine
            .as_ref()
            .map(|e| e.sample_rate)
            .unwrap_or(48_000.0);
        let info = self
            .engine
            .as_ref()
            .map(|e| e.info.clone())
            .unwrap_or_else(|| "audio engine not started".into());
        let err = self.engine_err.clone();

        egui::CentralPanel::default().show(root, |ui| {
            let preset = &mut self.preset;
            let selected = &mut self.selected;
            graph::eq_graph(ui, preset, selected, fs);
            ui.horizontal(|ui| {
                if let Some(err) = &err {
                    ui.colored_label(egui::Color32::LIGHT_RED, err);
                } else {
                    ui.label(egui::RichText::new(format!("Output: {info}")).weak());
                }
                ui.label(
                    egui::RichText::new(
                        "Прослушивание: Open WAV / Play tone (звук идёт через текущие настройки; BYPASS — сравнение) | Ctrl+Z — отмена",
                    )
                    .weak(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(egui::RichText::new(&self.status).weak());
                });
            });
        });

        self.sync_engine();
        root.ctx()
            .request_repaint_after(std::time::Duration::from_millis(100));
    }
}

/// Отчёты об ошибках GUI: паники и сбой запуска пишутся в
/// %APPDATA%\WibeEQ\ui_error.log (окно без консоли их иначе не покажет).
fn log_error_report(msg: &str) {
    use std::io::Write;
    let path = wibeeq_common::session_path().with_file_name("ui_error.log");
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = writeln!(f, "[{unix}] {msg}");
    }
}

fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| log_error_report(&format!("PANIC {info}"))));
}

fn main() -> eframe::Result {
    install_panic_hook();
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    // The Vulkan loader on this machine hangs before the first present
    // (OBS hook layer); DX12 is reliable on Windows 10+.
    if std::env::var_os("WGPU_BACKEND").is_none() {
        unsafe { std::env::set_var("WGPU_BACKEND", "d3d12") };
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 780.0])
            .with_min_inner_size([960.0, 560.0])
            .with_title("WibeEQ"),
        ..Default::default()
    };
    let result = eframe::run_native(
        "WibeEQ",
        options,
        Box::new(|cc| {
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            Ok(Box::new(WibeEqApp::new(cc)))
        }),
    );
    if let Err(e) = &result {
        log_error_report(&format!("не удалось запустить окно: {e}"));
    }
    result
}
