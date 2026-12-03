// COM-объект реализован вручную (не через #[implement]): audiodg создаёт SFX-APO
// агрегированным (pUnkOuter != NULL, riid = IUnknown), поэтому нужны раздельные
// делегирующий и неделегирующий IUnknown — схема как в EqualizerAPO:
// фабрика возвращает неделегирующий IUnknown, делегирующие методы пересылают
// вызовы в pUnkOuter. Размен: храним сырые указатели, поэтому clippy отключён.
#![allow(clippy::not_unsafe_ptr_arg_deref, clippy::mut_from_ref)]
use core::ffi::c_void;
use core::mem::{offset_of, size_of, ManuallyDrop};
use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};
use std::sync::Arc;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Media::Audio::Apo::*;
use windows::Win32::Media::Audio::{WAVEFORMATEX, WAVEFORMATEXTENSIBLE};
use windows::Win32::System::Com::{CoTaskMemAlloc, IClassFactory, IClassFactory_Impl};
use windows_core::{implement, ComObjectInner, Interface, BOOL, GUID, HRESULT};

use wibeeq_common::{load_preset, ParamSet, ParamSlot, ReloadEvent};

use crate::process::ApoCore;

pub const CLSID_WIBEEQ_SFX: GUID = GUID::from_u128(0x8b5a7c3d_2f6e_4a91_b0d4_6e2f8a5c1d77);

const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE_TAG: u16 = 0xFFFE;
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
const KSDATAFORMAT_TYPE_AUDIO: GUID = GUID::from_u128(0x73647561_0000_0010_8000_00aa00389b71);

const S_OK: HRESULT = HRESULT(0);
const S_FALSE: HRESULT = HRESULT(1);
const E_POINTER: HRESULT = HRESULT(0x8000_4003u32 as i32);
const E_NOINTERFACE: HRESULT = HRESULT(0x8000_4002u32 as i32);
const E_INVALIDARG: HRESULT = HRESULT(0x8007_0057u32 as i32);
const E_OUTOFMEMORY: HRESULT = HRESULT(0x8007_000Eu32 as i32);
const CLASS_E_CLASSNOTAVAILABLE: HRESULT = HRESULT(0x8004_0111u32 as i32);

static LIVE_OBJECTS: AtomicI32 = AtomicI32::new(0);

unsafe fn abi_of<T: windows_core::Interface>(iface: T) -> *mut c_void {
    let p: *mut c_void = unsafe { std::mem::transmute_copy(&iface) };
    std::mem::forget(iface);
    p
}

fn parse_format(wfex: *const WAVEFORMATEX) -> Option<(u32, u32)> {
    if wfex.is_null() {
        return None;
    }
    let f = unsafe { &*wfex };
    let float32 = match f.wFormatTag {
        WAVE_FORMAT_IEEE_FLOAT => f.wBitsPerSample == 32,
        WAVE_FORMAT_EXTENSIBLE_TAG => {
            if f.cbSize < 22 {
                return None;
            }
            let ext = wfex as *const WAVEFORMATEXTENSIBLE;
            let sub = unsafe { std::ptr::addr_of!((*ext).SubFormat).read_unaligned() };
            sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT && f.wBitsPerSample == 32
        }
        _ => false,
    };
    if !float32 {
        return None;
    }
    let channels = f.nChannels as u32;
    let rate = f.nSamplesPerSec;
    if !(1..=8).contains(&channels) || !(8_000..=384_000).contains(&rate) {
        return None;
    }
    Some((channels, rate))
}

fn format_of(mt: &IAudioMediaType) -> Option<(u32, u32)> {
    parse_format(unsafe { mt.GetAudioFormat() })
}

// Заимствование интерфейса из сырого ABI-указателя без AddRef/Release.
unsafe fn borrow_mt(p: *mut c_void) -> ManuallyDrop<IAudioMediaType> {
    ManuallyDrop::new(unsafe { std::mem::transmute_copy::<*mut c_void, IAudioMediaType>(&p) })
}

#[implement(IAudioMediaType)]
pub struct F32MediaType {
    wfex: UnsafeCell<WAVEFORMATEX>,
}

impl F32MediaType {
    pub fn create(channels: u32, rate: u32) -> IAudioMediaType {
        F32MediaType {
            wfex: UnsafeCell::new(WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
                nChannels: channels as u16,
                nSamplesPerSec: rate,
                nAvgBytesPerSec: rate * channels * 4,
                nBlockAlign: (channels * 4) as u16,
                wBitsPerSample: 32,
                cbSize: 0,
            }),
        }
        .into_object()
        .to_interface()
    }
}

impl IAudioMediaType_Impl for F32MediaType_Impl {
    fn IsCompressedFormat(&self) -> windows_core::Result<BOOL> {
        Ok(BOOL(0))
    }

    fn IsEqual(&self, other: windows_core::Ref<'_, IAudioMediaType>) -> windows_core::Result<u32> {
        let mine = parse_format(self.wfex.get());
        let theirs = other.as_ref().and_then(format_of);
        if mine.is_some() && mine == theirs {
            Ok(0)
        } else {
            Err(windows_core::Error::new(S_FALSE, "formats differ"))
        }
    }

    fn GetAudioFormat(&self) -> *mut WAVEFORMATEX {
        self.wfex.get()
    }

    fn GetUncompressedAudioFormat(
        &self,
        out: *mut UNCOMPRESSEDAUDIOFORMAT,
    ) -> windows_core::Result<()> {
        if out.is_null() {
            return Err(windows_core::Error::new(E_POINTER, "null out"));
        }
        let f = unsafe { &*self.wfex.get() };
        unsafe {
            *out = UNCOMPRESSEDAUDIOFORMAT {
                guidFormatType: KSDATAFORMAT_TYPE_AUDIO,
                dwSamplesPerFrame: f.nChannels as u32,
                dwBytesPerSampleContainer: 4,
                dwValidBitsPerSample: 32,
                fFramesPerSecond: f.nSamplesPerSec as f32,
                dwChannelMask: 0,
            };
        }
        Ok(())
    }
}

struct Inner {
    core: ApoCore,
    channels: usize,
}

// Раскладка: каждый интерфейс — отдельный "фасет" (поле с указателем на свою
// vtable). Мэппинг фасет->объект идёт через offset_of! (container_of).
#[repr(C)]
struct WibeEqApo {
    vt_unknown: *const windows_core::IUnknown_Vtbl,
    vt_apo: *const IAudioProcessingObject_Vtbl,
    vt_conf: *const IAudioProcessingObjectConfiguration_Vtbl,
    vt_rt: *const IAudioProcessingObjectRT_Vtbl,
    vt_sfx: *const IAudioSystemEffects_Vtbl,
    vt_sfx2: *const IAudioSystemEffects2_Vtbl,
    // pUnkOuter. Не владеем ссылкой (как в EqualizerAPO): AddRef/Release на нём
    // делает только внешний объект. При неагрегированном создании указывает на
    // собственный неделегирующий фасет.
    outer: *mut c_void,
    refs: AtomicU32,
    slot: Arc<ParamSlot>,
    inner: UnsafeCell<Inner>,
    monitor: UnsafeCell<Option<std::thread::JoinHandle<()>>>,
}

const OFF_UNKNOWN: usize = offset_of!(WibeEqApo, vt_unknown);
const OFF_APO: usize = offset_of!(WibeEqApo, vt_apo);
const OFF_CONF: usize = offset_of!(WibeEqApo, vt_conf);
const OFF_RT: usize = offset_of!(WibeEqApo, vt_rt);
const OFF_SFX: usize = offset_of!(WibeEqApo, vt_sfx);
const OFF_SFX2: usize = offset_of!(WibeEqApo, vt_sfx2);

impl WibeEqApo {
    fn raw_new(outer: *mut c_void) -> *mut WibeEqApo {
        LIVE_OBJECTS.fetch_add(1, Ordering::Relaxed);
        Box::into_raw(Box::new(WibeEqApo {
            vt_unknown: &ND_UNKNOWN_VTBL,
            vt_apo: &APO_VTBL,
            vt_conf: &CONF_VTBL,
            vt_rt: &RT_VTBL,
            vt_sfx: &SFX_VTBL,
            vt_sfx2: &SFX2_VTBL,
            outer,
            refs: AtomicU32::new(1),
            slot: Arc::new(ParamSlot::new()),
            inner: UnsafeCell::new(Inner {
                core: ApoCore::new(48_000.0),
                channels: 2,
            }),
            monitor: UnsafeCell::new(None),
        }))
    }

    fn inner(&self) -> &mut Inner {
        unsafe { &mut *self.inner.get() }
    }
}

impl Drop for WibeEqApo {
    fn drop(&mut self) {
        LIVE_OBJECTS.fetch_sub(1, Ordering::Relaxed);
    }
}

unsafe fn obj_from(this: *mut c_void, off: usize) -> *mut WibeEqApo {
    unsafe { (this as *mut u8).sub(off) as *mut WibeEqApo }
}

unsafe fn facet(base: *mut WibeEqApo, off: usize) -> *mut c_void {
    unsafe { (base as *mut u8).add(off) as *mut c_void }
}

unsafe fn outer_vtable_of(obj: &WibeEqApo) -> (*const windows_core::IUnknown_Vtbl, *mut c_void) {
    let outer = obj.outer;
    let vt = unsafe { *(outer as *const *const windows_core::IUnknown_Vtbl) };
    (vt, outer)
}

/// Всегда пишет важные события (загрузка, инициализация, ошибки, паники) в
/// %ProgramData%\WibeEQ\apo.log — в отличие от trace() не требует trace_on.
/// При превышении 2 МБ старое содержимое уходит в apo.1.log (одно поколение).
pub(crate) fn elog(msg: impl std::fmt::Display) {
    use std::io::Write;
    let base = wibeeq_common::config_path().with_file_name("apo.log");
    if std::fs::metadata(&base)
        .map(|m| m.len() > 2 * 1024 * 1024)
        .unwrap_or(false)
    {
        let _ = std::fs::rename(&base, wibeeq_common::config_path().with_file_name("apo.1.log"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&base)
    {
        let micros = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_micros())
            .unwrap_or(0);
        let _ = writeln!(f, "[{micros} pid={}] {msg}", std::process::id());
    }
}

// Диагностическая трассировка. Включается наличием файла trace_on в каталоге config.
pub(crate) fn trace(msg: impl std::fmt::Display) {
    use std::io::Write;
    static FILE: std::sync::OnceLock<std::sync::Mutex<Option<std::fs::File>>> = std::sync::OnceLock::new();
    let m = FILE.get_or_init(|| {
        let dir = wibeeq_common::config_path().with_file_name("trace_on");
        if !dir.exists() {
            return std::sync::Mutex::new(None);
        }
        let path = wibeeq_common::config_path().with_file_name("trace.txt");
        std::sync::Mutex::new(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .ok(),
        )
    });
    if let Ok(mut g) = m.lock()
        && let Some(f) = g.as_mut()
    {
        let micros = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_micros())
            .unwrap_or(0);
        let _ = writeln!(
            f,
            "[{micros} pid={} {:?}] {msg}",
            std::process::id(),
            std::thread::current().id()
        );
        let _ = f.flush();
    }
}

// RVA обратных адресов вызова (от базы модуля хоста) — привязка к сайтам audiodg.
pub(crate) fn callers() -> String {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn RtlCaptureStackBackTrace(skip: u32, count: u32, frames: *mut *mut c_void, hash: *mut u32) -> u16;
        fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    }
    let mut frames = [core::ptr::null_mut::<c_void>(); 5];
    let n = unsafe { RtlCaptureStackBackTrace(1, 5, frames.as_mut_ptr(), core::ptr::null_mut()) };
    let base = unsafe { GetModuleHandleW(core::ptr::null()) } as usize;
    let mut s = String::new();
    for f in frames.iter().take(n as usize) {
        s.push_str(&format!(" {:#x}", (*f as usize).wrapping_sub(base)));
    }
    s
}

fn install_panic_hook() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        std::panic::set_hook(Box::new(|info| {
            elog(format_args!("PANIC {info}"));
        }));
    });
}

fn write_marker(name: &str, extra: &str) {    let cfg = wibeeq_common::config_path();
    let Some(dir) = cfg.parent() else {
        return;
    };
    let unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let _ = std::fs::write(
        dir.join(name),
        format!("pid={} unix={} {extra}\n", std::process::id(), unix),
    );
}

fn write_load_marker() {
    write_marker("apo_loaded.txt", "");
}

fn write_create_marker(aggregated: bool, riid: &GUID) {
    write_marker("apo_create.txt", &format!("aggregated={aggregated} riid={riid:?}"));
}

fn monitor_loop(slot: Arc<ParamSlot>) {
    let event = ReloadEvent::open();
    // Первичная загрузка обязательна: иначе стартовый sig (None при недоступном
    // файле) совпадает с last_sig и конфиг не читается до первого изменения.
    slot.write(ParamSet::from_preset(&load_preset()));
    let mut last_sig = std::fs::metadata(wibeeq_common::config_path())
        .ok()
        .map(|m| (m.len(), m.modified().ok()));
    loop {
        match &event {
            Some(ev) => {
                ev.wait(500);
            }
            None => std::thread::sleep(std::time::Duration::from_millis(500)),
        }
        let sig = std::fs::metadata(wibeeq_common::config_path())
            .ok()
            .map(|m| (m.len(), m.modified().ok()));
        if sig != last_sig {
            last_sig = sig;
            let preset = load_preset();
            slot.write(ParamSet::from_preset(&preset));
        }
    }
}

// Команды делегирующего IUnknown (для каждого фасета — свой this/offset).
macro_rules! delegating_thunks {
    ($qi:ident, $ar:ident, $rel:ident, $off:expr, $name:expr) => {
        unsafe extern "system" fn $qi(
            this: *mut c_void,
            iid: *const GUID,
            ppv: *mut *mut c_void,
        ) -> HRESULT {
            unsafe {
                let obj = &*obj_from(this, $off);
                let (vt, outer) = outer_vtable_of(obj);
                let hr = ((*vt).QueryInterface)(outer, iid, ppv);
                trace(format_args!(
                    "deleg QI {} this={this:p} outer={outer:p} hr=0x{:08X}",
                    $name,
                    hr.0 as u32
                ));
                hr
            }
        }

        unsafe extern "system" fn $ar(this: *mut c_void) -> u32 {
            unsafe {
                let obj = &*obj_from(this, $off);
                let (vt, outer) = outer_vtable_of(obj);
                let r = ((*vt).AddRef)(outer);
                trace(format_args!("deleg AddRef {} this={this:p} outer={outer:p} -> {r}", $name));
                r
            }
        }

        unsafe extern "system" fn $rel(this: *mut c_void) -> u32 {
            unsafe {
                let obj = &*obj_from(this, $off);
                let (vt, outer) = outer_vtable_of(obj);
                let r = ((*vt).Release)(outer);
                trace(format_args!("deleg Release {} this={this:p} outer={outer:p} -> {r}", $name));
                r
            }
        }
    };
}

delegating_thunks!(delg_apo_qi, delg_apo_ar, delg_apo_rel, OFF_APO, "APO");
delegating_thunks!(delg_conf_qi, delg_conf_ar, delg_conf_rel, OFF_CONF, "CONF");
delegating_thunks!(delg_rt_qi, delg_rt_ar, delg_rt_rel, OFF_RT, "RT");
delegating_thunks!(delg_sfx_qi, delg_sfx_ar, delg_sfx_rel, OFF_SFX, "SFX");
delegating_thunks!(delg_sfx2_qi, delg_sfx2_ar, delg_sfx2_rel, OFF_SFX2, "SFX2");

// Неделегирующий IUnknown: собственная идентичность и собственный счётчик.
unsafe extern "system" fn nd_query_interface(
    this: *mut c_void,
    iid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    unsafe {
        if iid.is_null() || ppv.is_null() {
            return E_POINTER;
        }
        *ppv = core::ptr::null_mut();
        let base = this as *mut WibeEqApo;
        let want = &*iid;
        let off = if *want == windows_core::IUnknown::IID {
            OFF_UNKNOWN
        } else if *want == IAudioProcessingObject::IID {
            OFF_APO
        } else if *want == IAudioProcessingObjectConfiguration::IID {
            OFF_CONF
        } else if *want == IAudioProcessingObjectRT::IID {
            OFF_RT
        } else if *want == IAudioSystemEffects::IID {
            OFF_SFX
        } else if *want == IAudioSystemEffects2::IID {
            OFF_SFX2
        } else {
            trace(format_args!(
                "ND QI this={this:p} iid={:?} -> E_NOINTERFACE{}",
                *want,
                callers()
            ));
            return E_NOINTERFACE;
        };
        (*base).refs.fetch_add(1, Ordering::SeqCst);
        if off != OFF_UNKNOWN {
            // Каждый выданный наружу фасет держит ссылку на внешний объект:
            // на этом audiodg строит учёт времени жизни обёртки APO (иначе
            // обёртка освобождается в конце init и остаётся висячий хэндл).
            let (vt, outer) = outer_vtable_of(&*base);
            ((*vt).AddRef)(outer);
        }
        *ppv = facet(base, off);
        trace(format_args!(
            "ND QI this={this:p} iid={:?} -> off={off} refs={}{}",
            *want,
            (*base).refs.load(Ordering::SeqCst),
            callers()
        ));
        S_OK
    }
}

unsafe extern "system" fn nd_add_ref(this: *mut c_void) -> u32 {
    unsafe {
        let base = this as *mut WibeEqApo;
        let r = (*base).refs.fetch_add(1, Ordering::SeqCst) + 1;
        trace(format_args!("ND AddRef this={this:p} -> {r}"));
        r
    }
}

unsafe extern "system" fn nd_release(this: *mut c_void) -> u32 {
    unsafe {
        let base = this as *mut WibeEqApo;
        let prev = (*base).refs.fetch_sub(1, Ordering::SeqCst);
        trace(format_args!("ND Release this={this:p} prev={prev}{}", callers()));
        if prev == 1 {
            drop(Box::from_raw(base));
            0
        } else {
            prev - 1
        }
    }
}

static ND_UNKNOWN_VTBL: windows_core::IUnknown_Vtbl = windows_core::IUnknown_Vtbl {
    QueryInterface: nd_query_interface,
    AddRef: nd_add_ref,
    Release: nd_release,
};

// --- IAudioProcessingObject ---

unsafe extern "system" fn apo_reset(_this: *mut c_void) -> HRESULT {
    S_OK
}

unsafe extern "system" fn apo_get_latency(_this: *mut c_void, ptime: *mut i64) -> HRESULT {
    if ptime.is_null() {
        return E_POINTER;
    }
    unsafe { *ptime = 0 };
    S_OK
}

unsafe extern "system" fn apo_get_registration_properties(
    _this: *mut c_void,
    out: *mut *mut APO_REG_PROPERTIES,
) -> HRESULT {
    trace(format_args!("GetRegistrationProperties called this={_this:p} out={out:p}"));
    if out.is_null() {
        return E_POINTER;
    }
    // Как у всех рабочих APO (EqualizerAPO, Waves): в списке интерфейсов только
    // IAudioProcessingObject. Движок строит обёртки по этому списку; расширенный
    // список уводит его в ветку с невалидным указателем (проверено: AV в audiodg).
    let interfaces = [IAudioProcessingObject::IID];
    let size = size_of::<APO_REG_PROPERTIES>() + (interfaces.len() - 1) * size_of::<GUID>();
    let mem = unsafe { CoTaskMemAlloc(size) } as *mut u8;
    if mem.is_null() {
        return E_OUTOFMEMORY;
    }
    unsafe {
        mem.write_bytes(0, size);
        let props = mem as *mut APO_REG_PROPERTIES;
        (*props).clsid = CLSID_WIBEEQ_SFX;
        // INPLACE|SAMPLESPERFRAME_MUST_MATCH — как у Waves MaxxAudio (flags=9).
        (*props).Flags = APO_FLAG(APO_FLAG_INPLACE.0 | 8);
        for (i, c) in "WibeEQ SFX".encode_utf16().enumerate() {
            (*props).szFriendlyName[i] = c;
        }
        for (i, c) in "WibeEQ project".encode_utf16().enumerate() {
            (*props).szCopyrightInfo[i] = c;
        }
        (*props).u32MajorVersion = 1;
        (*props).u32MinorVersion = 0;
        (*props).u32MinInputConnections = 1;
        (*props).u32MaxInputConnections = 1;
        (*props).u32MinOutputConnections = 1;
        (*props).u32MaxOutputConnections = 1;
        (*props).u32MaxInstances = u32::MAX;
        (*props).u32NumAPOInterfaces = interfaces.len() as u32;
        let list = &raw mut (*props).iidAPOInterfaceList as *mut GUID;
        for (i, iid) in interfaces.iter().enumerate() {
            list.add(i).write(*iid);
        }
        *out = props;
    }
    S_OK
}

unsafe extern "system" fn apo_initialize(this: *mut c_void, cb: u32, data: *const u8) -> HRESULT {
    trace(format_args!("Initialize called this={this:p} cb={cb} data={data:p}"));
    if data.is_null() && cb != 0 {
        elog(format_args!("Initialize E_INVALIDARG: cb={cb}, data=null"));
        return E_INVALIDARG;
    }
    if !data.is_null() && cb == 0 {
        elog("Initialize E_POINTER: cb=0, data!=null");
        return E_POINTER;
    }
    // Маркер загрузки: audiodg вызывает Initialize после успешного создания APO.
    write_load_marker();
    elog(format_args!("Initialize ok this={this:p} cb={cb}"));
    let obj = unsafe { &*obj_from(this, OFF_APO) };
    unsafe {
        if (*obj.monitor.get()).is_none() {
            let slot = obj.slot.clone();
            *obj.monitor.get() = Some(std::thread::spawn(move || monitor_loop(slot)));
        }
    }
    S_OK
}

unsafe extern "system" fn apo_is_input_format_supported(
    _this: *mut c_void,
    opposite: *mut c_void,
    requested: *mut c_void,
    out: *mut *mut c_void,
) -> HRESULT {
    trace(format_args!(
        "IsInputFormatSupported this={_this:p} opp={opposite:p} req={requested:p} out={out:p}"
    ));
    unsafe {
        if out.is_null() {
            return E_POINTER;
        }
        *out = core::ptr::null_mut();
        if !requested.is_null() {
            let req = borrow_mt(requested);
            if format_of(&req).is_some() {
                *out = abi_of((*req).clone());
                return S_OK;
            }
        }
        let (ch, rate) = if !opposite.is_null() {
            let opp = borrow_mt(opposite);
            format_of(&opp).unwrap_or((2, 48_000))
        } else {
            (2, 48_000)
        };
        *out = abi_of(F32MediaType::create(ch, rate));
        S_OK
    }
}

unsafe extern "system" fn apo_is_output_format_supported(
    _this: *mut c_void,
    opposite: *mut c_void,
    requested: *mut c_void,
    out: *mut *mut c_void,
) -> HRESULT {
    unsafe {
        if out.is_null() {
            return E_POINTER;
        }
        *out = core::ptr::null_mut();
        let in_fmt = if !opposite.is_null() {
            Some(borrow_mt(opposite))
        } else {
            None
        };
        let in_format = in_fmt.as_ref().and_then(|m| format_of(m));
        if !requested.is_null() {
            let req = borrow_mt(requested);
            if let Some(fmt) = format_of(&req)
                && (in_format.is_none() || in_format == Some(fmt))
            {
                *out = abi_of((*req).clone());
                return S_OK;
            }
        }
        match in_format {
            Some((ch, rate)) => *out = abi_of(F32MediaType::create(ch, rate)),
            None => {
                if !requested.is_null() {
                    let req = borrow_mt(requested);
                    *out = abi_of((*req).clone());
                } else {
                    *out = abi_of(F32MediaType::create(2, 48_000));
                }
            }
        }
        S_OK
    }
}

unsafe extern "system" fn apo_get_input_channel_count(
    this: *mut c_void,
    out: *mut u32,
) -> HRESULT {
    trace(format_args!("GetInputChannelCount this={this:p}"));
    if out.is_null() {
        return E_POINTER;
    }
    let obj = unsafe { &*obj_from(this, OFF_APO) };
    unsafe { *out = obj.inner().channels as u32 };
    S_OK
}

static APO_VTBL: IAudioProcessingObject_Vtbl = IAudioProcessingObject_Vtbl {
    base__: windows_core::IUnknown_Vtbl {
        QueryInterface: delg_apo_qi,
        AddRef: delg_apo_ar,
        Release: delg_apo_rel,
    },
    Reset: apo_reset,
    GetLatency: apo_get_latency,
    GetRegistrationProperties: apo_get_registration_properties,
    Initialize: apo_initialize,
    IsInputFormatSupported: apo_is_input_format_supported,
    IsOutputFormatSupported: apo_is_output_format_supported,
    GetInputChannelCount: apo_get_input_channel_count,
};

// --- IAudioProcessingObjectConfiguration ---

unsafe extern "system" fn conf_lock_for_process(
    this: *mut c_void,
    num_in: u32,
    inputs: *const *const APO_CONNECTION_DESCRIPTOR,
    num_out: u32,
    _outputs: *const *const APO_CONNECTION_DESCRIPTOR,
) -> HRESULT {
    trace(format_args!("LockForProcess this={this:p} in={num_in} out={num_out}"));
    if num_in != 1 || num_out != 1 || inputs.is_null() {
        elog(format_args!(
            "LockForProcess E_INVALIDARG: in={num_in} out={num_out} inputs=null? {}",
            inputs.is_null()
        ));
        return E_INVALIDARG;
    }
    let desc = unsafe { &**inputs };
    let fmt = match desc.pFormat.as_ref().and_then(format_of) {
        Some(f) => f,
        None => {
            elog("LockForProcess E_INVALIDARG: формат входа не float32");
            return E_INVALIDARG;
        }
    };
    let obj = unsafe { &*obj_from(this, OFF_CONF) };
    let inner = obj.inner();
    inner.channels = fmt.0 as usize;
    inner.core.set_sample_rate(fmt.1 as f64);
    elog(format_args!(
        "LockForProcess ok ch={} rate={}",
        fmt.0, fmt.1
    ));
    S_OK
}

unsafe extern "system" fn conf_unlock_for_process(this: *mut c_void) -> HRESULT {
    trace(format_args!("UnlockForProcess this={this:p}"));
    S_OK
}

static CONF_VTBL: IAudioProcessingObjectConfiguration_Vtbl =
    IAudioProcessingObjectConfiguration_Vtbl {
        base__: windows_core::IUnknown_Vtbl {
            QueryInterface: delg_conf_qi,
            AddRef: delg_conf_ar,
            Release: delg_conf_rel,
        },
        LockForProcess: conf_lock_for_process,
        UnlockForProcess: conf_unlock_for_process,
    };

// --- IAudioProcessingObjectRT ---

unsafe extern "system" fn rt_process(
    this: *mut c_void,
    num_in: u32,
    inputs: *const *const APO_CONNECTION_PROPERTY,
    num_out: u32,
    outputs: *mut *mut APO_CONNECTION_PROPERTY,
) {
    static RT_CALLS: AtomicU32 = AtomicU32::new(0);
    let n = RT_CALLS.fetch_add(1, Ordering::Relaxed);
    if n < 30 {
        trace(format_args!(
            "APOProcess #{n} this={this:p} in={num_in} out={num_out}"
        ));
    }
    if num_in != 1 || num_out != 1 || inputs.is_null() || outputs.is_null() {
        return;
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let obj = &*obj_from(this, OFF_RT);
        let pin = &**inputs;
        let pout = &mut **outputs;
        let inner = obj.inner();
        let frames = pin.u32ValidFrameCount as usize;
        let channels = inner.channels.max(1);
        let samples = frames * channels;
        if samples == 0 || pin.pBuffer == 0 || pout.pBuffer == 0 {
            pout.u32ValidFrameCount = pin.u32ValidFrameCount;
            pout.u32BufferFlags = pin.u32BufferFlags;
            return;
        }
        let in_buf = pin.pBuffer as *const f32;
        let out_buf = pout.pBuffer as *mut f32;
        let pk_in = if n < 12 {
            std::slice::from_raw_parts(in_buf, samples)
                .iter()
                .fold(0.0f32, |m, v| m.max(v.abs()))
        } else {
            0.0
        };
        if in_buf != out_buf {
            std::ptr::copy_nonoverlapping(in_buf, out_buf, samples);
        }
        let buf = std::slice::from_raw_parts_mut(out_buf, samples);
        inner.core.process_interleaved(buf, channels, &obj.slot);
        if n < 12 {
            let pk_out = buf.iter().fold(0.0f32, |m, v| m.max(v.abs()));
            trace(format_args!(
                "APOProcess #{n} peaks in={pk_in:.4} out={pk_out:.4} frames={frames}"
            ));
        }
        pout.u32ValidFrameCount = pin.u32ValidFrameCount;
        pout.u32BufferFlags = pin.u32BufferFlags;
    }));
    if result.is_err() {
        elog("PANIC перехвачен в APOProcess — кадр пропущен как passthrough");
    }
}

unsafe extern "system" fn rt_calc_input_frames(_this: *mut c_void, output: u32) -> u32 {
    output
}

unsafe extern "system" fn rt_calc_output_frames(_this: *mut c_void, input: u32) -> u32 {
    input
}

static RT_VTBL: IAudioProcessingObjectRT_Vtbl = IAudioProcessingObjectRT_Vtbl {
    base__: windows_core::IUnknown_Vtbl {
        QueryInterface: delg_rt_qi,
        AddRef: delg_rt_ar,
        Release: delg_rt_rel,
    },
    APOProcess: rt_process,
    CalcInputFrames: rt_calc_input_frames,
    CalcOutputFrames: rt_calc_output_frames,
};

// --- IAudioSystemEffects / IAudioSystemEffects2 ---

static SFX_VTBL: IAudioSystemEffects_Vtbl = IAudioSystemEffects_Vtbl {
    base__: windows_core::IUnknown_Vtbl {
        QueryInterface: delg_sfx_qi,
        AddRef: delg_sfx_ar,
        Release: delg_sfx_rel,
    },
};

unsafe extern "system" fn sfx2_get_effects_list(
    _this: *mut c_void,
    ppeffectsids: *mut *mut GUID,
    pnumeffects: *mut u32,
    _eventhandle: HANDLE,
) -> HRESULT {
    trace(format_args!("GetEffectsList this={_this:p}"));
    if ppeffectsids.is_null() || pnumeffects.is_null() {
        return E_POINTER;
    }
    // Как у Waves MaxxAudio: подэффектов нет — пустой список. Ненулевой список
    // заставляет движок создавать каждый GUID как отдельный эффект (рекурсия).
    unsafe {
        *ppeffectsids = core::ptr::null_mut();
        *pnumeffects = 0;
    }
    S_OK
}

static SFX2_VTBL: IAudioSystemEffects2_Vtbl = IAudioSystemEffects2_Vtbl {
    base__: IAudioSystemEffects_Vtbl {
        base__: windows_core::IUnknown_Vtbl {
            QueryInterface: delg_sfx2_qi,
            AddRef: delg_sfx2_ar,
            Release: delg_sfx2_rel,
        },
    },
    GetEffectsList: sfx2_get_effects_list,
};

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: windows_core::Ref<'_, windows_core::IUnknown>,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> windows_core::Result<()> {
        unsafe {
            if ppv.is_null() || riid.is_null() {
                return Err(windows_core::Error::new(E_POINTER, "null out"));
            }
            *ppv = core::ptr::null_mut();
            let outer_raw: *mut c_void = match outer.as_ref() {
                Some(u) => u.as_raw(),
                None => core::ptr::null_mut(),
            };
            let aggregated = !outer_raw.is_null();
            write_create_marker(aggregated, &*riid);
            trace(format_args!(
                "CreateInstance outer={outer_raw:p} aggregated={aggregated} riid={:?}",
                *riid
            ));
            // Как в EqualizerAPO: при агрегации audiodg запрашивает только IUnknown.
            if aggregated && *riid != windows_core::IUnknown::IID {
                return Err(windows_core::Error::new(E_NOINTERFACE, "aggregated: riid must be IUnknown"));
            }
            let base = WibeEqApo::raw_new(outer_raw);
            if outer_raw.is_null() {
                // Неагрегированный режим: делегирующие фасеты шлют AddRef/Release/QI
                // "наружу", поэтому внешним объектом должен быть собственный
                // неделегирующий IUnknown.
                (*base).outer = facet(base, OFF_UNKNOWN);
            }
            let nd = facet(base, OFF_UNKNOWN);
            let hr = nd_query_interface(nd, riid, ppv);
            nd_release(nd);
            trace(format_args!("CreateInstance result hr=0x{:08X}", hr.0 as u32));
            elog(format_args!(
                "CreateInstance outer={outer_raw:p} aggregated={aggregated} hr=0x{:08X}",
                hr.0 as u32
            ));
            if hr == S_OK {
                Ok(())
            } else {
                Err(windows_core::Error::from_hresult(hr))
            }
        }
    }

    fn LockServer(&self, _lock: BOOL) -> windows_core::Result<()> {
        Ok(())
    }
}

#[unsafe(no_mangle)]
unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    unsafe {
        if ppv.is_null() || riid.is_null() || rclsid.is_null() {
            return E_POINTER;
        }
        *ppv = core::ptr::null_mut();
        install_panic_hook();
        write_marker("apo_classobject.txt", "");
        elog("DLL загружена в хост-процесс (DllGetClassObject)");
        trace(format_args!("DllGetClassObject rclsid={:?} riid={:?}", *rclsid, *riid));
        if *rclsid != CLSID_WIBEEQ_SFX {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let factory = Factory.into_object();
        let raw = if *riid == IClassFactory::IID {
            abi_of(factory.to_interface::<IClassFactory>())
        } else if *riid == windows_core::IUnknown::IID {
            abi_of(factory.to_interface::<windows_core::IUnknown>())
        } else {
            core::ptr::null_mut()
        };
        if raw.is_null() {
            E_NOINTERFACE
        } else {
            *ppv = raw;
            S_OK
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "system" fn DllCanUnloadNow() -> HRESULT {
    // Никогда не соглашаемся на выгрузку: движок держит указатели на наши
    // объекты/таблицы, а выгрузка посреди сессии = QI по освобождённой памяти.
    trace(format_args!(
        "DllCanUnloadNow live={} -> S_FALSE",
        LIVE_OBJECTS.load(Ordering::Relaxed)
    ));
    S_FALSE
}
