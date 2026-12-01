use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use wibeeq_dsp::{EqChain, FilterParams, StereoConvolver, ToneGen, ToneMode};

pub enum Command {
    Params {
        preamp_db: f64,
        bands: Vec<FilterParams>,
        bypass: bool,
    },
    Convolution(Option<(Vec<f64>, Vec<f64>, u32)>),
    ConvEnabled(bool),
    Tone(Option<(ToneMode, f64)>),
    File(Option<(Vec<f64>, Vec<f64>, u32)>),
}

struct FilePlay {
    l: Vec<f64>,
    r: Vec<f64>,
    ratio: f64,
    pos: f64,
}

struct State {
    fs: f64,
    rx: Receiver<Command>,
    chain: EqChain,
    band_count: usize,
    convolver: Option<StereoConvolver>,
    conv_enabled: bool,
    tone: Option<ToneGen>,
    file: Option<FilePlay>,
}

impl State {
    fn new(fs: f64, rx: Receiver<Command>) -> Self {
        Self {
            fs,
            rx,
            chain: EqChain::new(fs),
            band_count: 0,
            convolver: None,
            conv_enabled: false,
            tone: None,
            file: None,
        }
    }

    fn handle(&mut self, cmd: Command) {
        match cmd {
            Command::Params {
                preamp_db,
                bands,
                bypass,
            } => {
                self.chain.set_preamp_db(preamp_db);
                self.chain.set_bypass(bypass);
                if bands.len() != self.band_count {
                    self.chain.clear_bands();
                    for b in &bands {
                        self.chain.add_band(*b);
                    }
                    self.band_count = bands.len();
                } else {
                    for (i, b) in bands.iter().enumerate() {
                        self.chain.set_band(i, *b);
                    }
                }
            }
            Command::Convolution(Some((mut l, mut r, sr))) => {
                if sr as f64 != self.fs && !l.is_empty() {
                    let ratio = self.fs / sr as f64;
                    l = resample(&l, ratio);
                    r = resample(&r, ratio);
                }
                if l.is_empty() {
                    self.convolver = None;
                    return;
                }
                let part = 1024.min(l.len().next_power_of_two().max(16));
                let pad = part * l.len().div_ceil(part);
                l.resize(pad, 0.0);
                r.resize(pad, 0.0);
                self.convolver = Some(StereoConvolver::new(&l, &r, part));
            }
            Command::Convolution(None) => self.convolver = None,
            Command::ConvEnabled(v) => self.conv_enabled = v,
            Command::Tone(Some((mode, amp_db))) => {
                self.tone = Some(ToneGen::new(self.fs, mode, amp_db))
            }
            Command::Tone(None) => self.tone = None,
            Command::File(Some((l, r, sr))) => {
                if l.is_empty() {
                    self.file = None;
                } else {
                    self.file = Some(FilePlay {
                        l,
                        r,
                        ratio: sr as f64 / self.fs,
                        pos: 0.0,
                    });
                }
            }
            Command::File(None) => self.file = None,
        }
    }

    fn render(&mut self, frames: usize) -> (Vec<f64>, Vec<f64>) {
        let mut l = vec![0.0f64; frames];
        let mut r = vec![0.0f64; frames];
        if let Some(fp) = &mut self.file {
            let n = fp.l.len();
            for i in 0..frames {
                let p = fp.pos;
                let i0 = p as usize;
                let frac = p - i0 as f64;
                let a = i0 % n;
                let b = (i0 + 1) % n;
                l[i] = fp.l[a] + (fp.l[b] - fp.l[a]) * frac;
                r[i] = fp.r[a] + (fp.r[b] - fp.r[a]) * frac;
                fp.pos += fp.ratio;
                if fp.pos >= n as f64 {
                    fp.pos -= n as f64;
                }
            }
        }
        if let Some(t) = &mut self.tone {
            let mut tl = vec![0.0; frames];
            let mut tr = vec![0.0; frames];
            t.process(&mut tl, &mut tr);
            for i in 0..frames {
                l[i] += tl[i];
                r[i] += tr[i];
            }
        }
        self.chain.process(&mut l, &mut r);
        if self.conv_enabled
            && let Some(conv) = &mut self.convolver
        {
            let mut ol = vec![0.0; frames];
            let mut orr = vec![0.0; frames];
            conv.process(&l, &r, &mut ol, &mut orr);
            l = ol;
            r = orr;
        }
        (l, r)
    }
}

fn resample(src: &[f64], ratio: f64) -> Vec<f64> {
    if src.is_empty() {
        return Vec::new();
    }
    let out_len = ((src.len() as f64) * ratio) as usize;
    let mut out = Vec::with_capacity(out_len.max(16));
    for i in 0..out_len {
        let p = i as f64 / ratio;
        let i0 = (p as usize).min(src.len() - 1);
        let i1 = (i0 + 1).min(src.len() - 1);
        let frac = p - i0 as f64;
        out.push(src[i0] + (src[i1] - src[i0]) * frac);
    }
    out
}

pub struct AudioEngine {
    tx: Sender<Command>,
    _stream: cpal::Stream,
    pub info: String,
    pub sample_rate: f64,
}

impl AudioEngine {
    pub fn start() -> Result<Self, String> {
        let host = cpal::default_host();
        let device = host.default_output_device().ok_or("no output device")?;
        let name = device
            .description()
            .map(|d| d.name().to_owned())
            .unwrap_or_else(|_| "default".into());
        let supported = device
            .default_output_config()
            .map_err(|e| e.to_string())?;
        let fs = supported.sample_rate() as f64;
        let channels = supported.channels() as usize;
        let stream_cfg: cpal::StreamConfig = supported.config();
        let (tx, rx) = mpsc::channel::<Command>();
        let state = Arc::new(Mutex::new(State::new(fs, rx)));
        let stream = match supported.sample_format() {
            SampleFormat::F32 => build_stream::<f32>(&device, stream_cfg, state.clone())?,
            SampleFormat::I16 => build_stream::<i16>(&device, stream_cfg, state.clone())?,
            SampleFormat::U16 => build_stream::<u16>(&device, stream_cfg, state)?,
            f => return Err(format!("unsupported sample format {f:?}")),
        };
        stream.play().map_err(|e| e.to_string())?;
        Ok(Self {
            tx,
            _stream: stream,
            info: format!("{name} @ {} Hz, {channels}ch", fs as u32),
            sample_rate: fs,
        })
    }

    pub fn send(&self, cmd: Command) {
        let _ = self.tx.send(cmd);
    }
}

fn build_stream<T>(
    device: &cpal::Device,
    cfg: cpal::StreamConfig,
    state: Arc<Mutex<State>>,
) -> Result<cpal::Stream, String>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = (cfg.channels as usize).max(1);
    device
        .build_output_stream(
            cfg,
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                let mut st = match state.lock() {
                    Ok(s) => s,
                    Err(_) => return,
                };
                let cmds: Vec<Command> = st.rx.try_iter().collect();
                for cmd in cmds {
                    st.handle(cmd);
                }
                let frames = data.len() / channels;
                let (l, r) = st.render(frames);
                for (i, frame) in data.chunks_mut(channels).enumerate() {
                    if i >= frames {
                        break;
                    }
                    let lf = l[i].clamp(-1.0, 1.0) as f32;
                    let rf = r[i].clamp(-1.0, 1.0) as f32;
                    if channels == 1 {
                        frame[0] = T::from_sample((lf + rf) * 0.5);
                    } else {
                        frame[0] = T::from_sample(lf);
                        frame[1] = T::from_sample(rf);
                        for c in frame.iter_mut().skip(2) {
                            *c = T::from_sample(0.0f32);
                        }
                    }
                }
            },
            |e| eprintln!("audio stream error: {e}"),
            None,
        )
        .map_err(|e| e.to_string())
}
