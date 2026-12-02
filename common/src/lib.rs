use std::cell::UnsafeCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use wibeeq_dsp::{FilterParams, Preset};

pub const MAX_BANDS: usize = 32;

/// CLSID WibeEQ SFX APO (должен совпадать с wibeeq_apo::CLSID_WIBEEQ_SFX).
pub const CLSID_STR: &str = "{8B5A7C3D-2F6E-4A91-B0D4-6E2F8A5C1D77}";
/// PKEY_FX_EndpointEffectClsid (EFX) в FxProperties эндпоинта.
/// Именно `,14` читает audiodg на Win10 для потокового/endpoint-прохода;
/// проверено живым прогоном: при `,5` APO не загружался.
pub const SFX_PKEY_NAME: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},14";
/// Каталог FxProperties эндпоинта (относительно Render\<guid>).
pub const RENDER_KEY: &str =
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render";


#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParamSet {
    pub preamp_db: f64,
    pub bypass: bool,
    pub count: u32,
    pub bands: [FilterParams; MAX_BANDS],
}

impl Default for ParamSet {
    fn default() -> Self {
        Self {
            preamp_db: 0.0,
            bypass: false,
            count: 0,
            bands: [FilterParams::peak(1000.0, 0.0, 1.0); MAX_BANDS],
        }
    }
}

impl ParamSet {
    pub fn from_preset(p: &Preset) -> Self {
        let mut set = Self {
            preamp_db: p.preamp_db,
            bypass: p.bypass,
            count: p.bands.len().min(MAX_BANDS) as u32,
            bands: [FilterParams::peak(1000.0, 0.0, 1.0); MAX_BANDS],
        };
        for (i, b) in p.bands.iter().take(MAX_BANDS).enumerate() {
            set.bands[i] = b.params_or_unity();
        }
        set
    }
}

/// Single-writer / single-reader seqlock over a POD parameter set.
/// The writer (config monitor thread) never blocks; the reader (audio
/// thread) never locks and retries only on a torn read.
pub struct ParamSlot {
    seq: AtomicU64,
    data: UnsafeCell<ParamSet>,
}

unsafe impl Send for ParamSlot {}
unsafe impl Sync for ParamSlot {}

impl Default for ParamSlot {
    fn default() -> Self {
        Self::new()
    }
}

impl ParamSlot {
    pub fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            data: UnsafeCell::new(ParamSet::default()),
        }
    }

    pub fn write(&self, set: ParamSet) {
        let s = self.seq.load(Ordering::Relaxed);
        self.seq.store(s + 1, Ordering::Release);
        unsafe { *self.data.get() = set };
        self.seq.store(s + 2, Ordering::Release);
    }

    pub fn read(&self, last_seq: &mut u64) -> Option<ParamSet> {
        loop {
            let s = self.seq.load(Ordering::Acquire);
            if s == *last_seq {
                return None;
            }
            if s % 2 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let set = unsafe { *self.data.get() };
            if self.seq.load(Ordering::Acquire) == s {
                *last_seq = s;
                return Some(set);
            }
        }
    }
}

pub fn config_path() -> PathBuf {
    if let Ok(p) = std::env::var("WIBEEQ_CONFIG") {
        return PathBuf::from(p);
    }
    let root = std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into());
    PathBuf::from(root).join("WibeEQ").join("config.json")
}

pub fn ensure_config_dir() -> std::io::Result<()> {
    if let Some(dir) = config_path().parent() {
        std::fs::create_dir_all(dir)?;
    }
    Ok(())
}

pub fn load_preset() -> Preset {
    std::fs::read_to_string(config_path())
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

pub fn save_preset(preset: &Preset) -> std::io::Result<()> {
    ensure_config_dir()?;
    let path = config_path();
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(preset)?)?;
    std::fs::rename(&tmp, &path)
}

/// Состояние GUI для автосохранения (%APPDATA%\WibeEQ\session.json).
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Default)]
pub struct SessionState {
    #[serde(default)]
    pub preset: Preset,
    #[serde(default)]
    pub bypass: bool,
    #[serde(default)]
    pub sys_eq: bool,
}

pub fn session_path() -> PathBuf {
    if let Ok(p) = std::env::var("WIBEEQ_SESSION") {
        return PathBuf::from(p);
    }
    let root = std::env::var("APPDATA")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".into());
    PathBuf::from(root).join("WibeEQ").join("session.json")
}

pub fn save_session(state: &SessionState) -> std::io::Result<()> {
    let path = session_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(state)?)?;
    std::fs::rename(&tmp, &path)
}

pub fn load_session() -> Option<SessionState> {
    std::fs::read_to_string(session_path())
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
}

mod win {
    pub type Handle = *mut std::ffi::c_void;
    unsafe extern "system" {
        pub fn CreateEventW(
            attr: *mut std::ffi::c_void,
            manual: i32,
            initial: i32,
            name: *const u16,
        ) -> Handle;
        pub fn SetEvent(handle: Handle) -> i32;
        pub fn ResetEvent(handle: Handle) -> i32;
        pub fn WaitForSingleObject(handle: Handle, ms: u32) -> u32;
        pub fn CloseHandle(handle: Handle) -> i32;
    }
}

pub const RELOAD_EVENT_NAME: &str = "Local\\WibeEQ_ConfigReload";
const WAIT_OBJECT_0: u32 = 0;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub struct ReloadEvent(win::Handle);

impl ReloadEvent {
    pub fn open() -> Option<Self> {
        let name = wide(RELOAD_EVENT_NAME);
        let h = unsafe { win::CreateEventW(std::ptr::null_mut(), 0, 0, name.as_ptr()) };
        if h.is_null() {
            None
        } else {
            Some(Self(h))
        }
    }

    pub fn signal(&self) {
        unsafe { win::SetEvent(self.0) };
    }

    pub fn wait(&self, timeout_ms: u32) -> bool {
        unsafe {
            let r = win::WaitForSingleObject(self.0, timeout_ms) == WAIT_OBJECT_0;
            win::ResetEvent(self.0);
            r
        }
    }
}

impl Drop for ReloadEvent {
    fn drop(&mut self) {
        unsafe { win::CloseHandle(self.0) };
    }
}

pub fn signal_reload() {
    if let Some(ev) = ReloadEvent::open() {
        ev.signal();
    }
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use wibeeq_dsp::Band;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn seqlock_basic() {
        let slot = ParamSlot::new();
        let mut last = 0;
        assert!(slot.read(&mut last).is_none());
        let mut set = ParamSet::default();
        set.preamp_db = -3.5;
        set.count = 1;
        slot.write(set);
        assert_eq!(slot.read(&mut last), Some(set));
        assert!(slot.read(&mut last).is_none());
    }

    #[test]
    fn seqlock_no_torn_reads() {
        let slot = std::sync::Arc::new(ParamSlot::new());
        let writer = std::thread::spawn({
            let slot = slot.clone();
            move || {
                for marker in 1..200_000u32 {
                    let mut set = ParamSet::default();
                    let f = marker as f64;
                    for b in set.bands.iter_mut() {
                        b.freq = f;
                    }
                    set.preamp_db = f;
                    slot.write(set);
                }
            }
        });
        let mut last = 0;
        let mut prev = 0.0;
        let mut seen = 0u64;
        loop {
            if let Some(set) = slot.read(&mut last) {
                let f = set.preamp_db;
                assert!(set.bands.iter().all(|b| b.freq == f), "torn read");
                assert!(f >= prev, "stale read");
                prev = f;
                seen += 1;
                if f >= 199_999.0 {
                    break;
                }
            }
            if writer.is_finished() && slot.read(&mut last).is_none() && prev >= 199_999.0 {
                break;
            }
        }
        writer.join().unwrap();
        assert!(seen > 10, "reader saw only {seen} updates");
    }

    #[test]
    fn config_roundtrip_and_missing() {
        let _g = ENV_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("wibeeq-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        unsafe { std::env::set_var("WIBEEQ_CONFIG", &path) };

        assert_eq!(load_preset(), Preset::default());

        let mut preset = Preset::default();
        preset.name = "test".into();
        preset.preamp_db = -4.25;
        preset.bands.push(Band::peak(120.0, 3.5, 1.4));
        preset.bands.push(Band::low_shelf(90.0, -2.0));
        save_preset(&preset).unwrap();
        assert!(!path.with_extension("json.tmp").exists());
        assert_eq!(load_preset(), preset);

        std::fs::remove_file(&path).unwrap();
        unsafe { std::env::remove_var("WIBEEQ_CONFIG") };
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn param_set_from_preset_caps_and_disables() {
        let mut preset = Preset::default();
        preset.preamp_db = -1.0;
        preset.bands.push(Band::peak(100.0, 6.0, 2.0));
        let mut disabled = Band::peak(200.0, 9.0, 1.0);
        disabled.enabled = false;
        preset.bands.push(disabled);
        let set = ParamSet::from_preset(&preset);
        assert_eq!(set.count, 2);
        assert_eq!(set.bands[0].gain_db, 6.0);
        assert_eq!(set.bands[1].gain_db, 0.0);
    }
}
