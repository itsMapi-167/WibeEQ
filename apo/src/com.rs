// COM vtable-колбэки: разыменование сырых указателей и &mut из &self — часть контракта интерфейсов.
#![allow(clippy::not_unsafe_ptr_arg_deref, clippy::mut_from_ref)]
use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;

use windows::Win32::Media::Audio::Apo::*;
use windows::Win32::Media::Audio::{WAVEFORMATEX, WAVEFORMATEXTENSIBLE};
use windows::Win32::System::Com::{CoTaskMemAlloc, IClassFactory, IClassFactory_Impl};
use windows_core::{implement, ComObjectInner, Interface, GUID, HRESULT, BOOL};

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
const CLASS_E_NOAGGREGATION: HRESULT = HRESULT(0x8004_0110u32 as i32);

static LIVE_OBJECTS: AtomicI32 = AtomicI32::new(0);

unsafe fn abi_of<T: windows_core::Interface>(iface: T) -> *mut core::ffi::c_void {
    let p: *mut core::ffi::c_void = unsafe { std::mem::transmute_copy(&iface) };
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

#[implement(
    IAudioProcessingObject,
    IAudioProcessingObjectConfiguration,
    IAudioProcessingObjectRT,
    IAudioSystemEffects,
    IAudioSystemEffects2
)]
pub struct WibeEqApo {
    slot: Arc<ParamSlot>,
    inner: UnsafeCell<Inner>,
    monitor: UnsafeCell<Option<std::thread::JoinHandle<()>>>,
}

impl WibeEqApo {
    pub fn new() -> Self {
        LIVE_OBJECTS.fetch_add(1, Ordering::Relaxed);
        Self {
            slot: Arc::new(ParamSlot::new()),
            inner: UnsafeCell::new(Inner {
                core: ApoCore::new(48_000.0),
                channels: 2,
            }),
            monitor: UnsafeCell::new(None),
        }
    }

    fn inner(&self) -> &mut Inner {
        unsafe { &mut *self.inner.get() }
    }

    pub fn slot(&self) -> &Arc<ParamSlot> {
        &self.slot
    }
}

impl Default for WibeEqApo {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for WibeEqApo {
    fn drop(&mut self) {
        LIVE_OBJECTS.fetch_sub(1, Ordering::Relaxed);
    }
}

fn write_marker(name: &str, extra: &str) {
    let cfg = wibeeq_common::config_path();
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

impl IAudioProcessingObject_Impl for WibeEqApo_Impl {
    fn Reset(&self) -> windows_core::Result<()> {
        Ok(())
    }

    fn GetLatency(&self) -> windows_core::Result<i64> {
        Ok(0)
    }

    fn GetRegistrationProperties(&self) -> windows_core::Result<*mut APO_REG_PROPERTIES> {
        let interfaces = [
            IAudioProcessingObject::IID,
            IAudioProcessingObjectConfiguration::IID,
            IAudioProcessingObjectRT::IID,
        ];
        let size = size_of::<APO_REG_PROPERTIES>() + (interfaces.len() - 1) * size_of::<GUID>();
        let mem = unsafe { CoTaskMemAlloc(size) } as *mut u8;
        if mem.is_null() {
            return Err(windows_core::Error::new(E_OUTOFMEMORY, "CoTaskMemAlloc"));
        }
        unsafe {
            mem.write_bytes(0, size);
            let props = mem as *mut APO_REG_PROPERTIES;
            (*props).clsid = CLSID_WIBEEQ_SFX;
            (*props).Flags = APO_FLAG_DEFAULT;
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
            Ok(props)
        }
    }

    fn Initialize(&self, _cbdatasize: u32, _pbydata: *const u8) -> windows_core::Result<()> {
        // Маркер загрузки: audiodg вызывает Initialize один раз при загрузке APO.
        // Пишем pid+unix в ProgramData (не зависит от защиты audiodg как PPL) —
        // единственный надёжный способ снаружи подтвердить, что модуль загружен.
        write_load_marker();
        unsafe {
            if (*self.monitor.get()).is_none() {
                let slot = self.slot.clone();
                *self.monitor.get() = Some(std::thread::spawn(move || monitor_loop(slot)));
            }
        }
        Ok(())
    }

    fn IsInputFormatSupported(
        &self,
        opposite: windows_core::Ref<'_, IAudioMediaType>,
        requested: windows_core::Ref<'_, IAudioMediaType>,
    ) -> windows_core::Result<IAudioMediaType> {
        if let Some(mt) = requested.as_ref()
            && format_of(mt).is_some()
        {
            return Ok(mt.clone());
        }
        let (ch, rate) = opposite
            .as_ref()
            .and_then(format_of)
            .unwrap_or((2, 48_000));
        Ok(F32MediaType::create(ch, rate))
    }

    fn IsOutputFormatSupported(
        &self,
        opposite: windows_core::Ref<'_, IAudioMediaType>,
        requested: windows_core::Ref<'_, IAudioMediaType>,
    ) -> windows_core::Result<IAudioMediaType> {
        let in_fmt = opposite.as_ref().and_then(format_of);
        if let Some(mt) = requested.as_ref()
            && let Some(fmt) = format_of(mt)
            && (in_fmt.is_none() || in_fmt == Some(fmt))
        {
            return Ok(mt.clone());
        }
        match in_fmt {
            Some((ch, rate)) => Ok(F32MediaType::create(ch, rate)),
            None => match requested.as_ref() {
                Some(mt) => Ok(mt.clone()),
                None => Ok(F32MediaType::create(2, 48_000)),
            },
        }
    }

    fn GetInputChannelCount(&self) -> windows_core::Result<u32> {
        Ok(self.inner().channels as u32)
    }
}

impl IAudioProcessingObjectConfiguration_Impl for WibeEqApo_Impl {
    fn LockForProcess(
        &self,
        num_in: u32,
        inputs: *const *const APO_CONNECTION_DESCRIPTOR,
        num_out: u32,
        _outputs: *const *const APO_CONNECTION_DESCRIPTOR,
    ) -> windows_core::Result<()> {
        if num_in != 1 || num_out != 1 || inputs.is_null() {
            return Err(windows_core::Error::new(E_INVALIDARG, "expected 1 in / 1 out"));
        }
        let desc = unsafe { &**inputs };
        let fmt = desc
            .pFormat
            .as_ref()
            .and_then(format_of)
            .ok_or_else(|| windows_core::Error::new(E_INVALIDARG, "unsupported lock format"))?;
        let inner = self.inner();
        inner.channels = fmt.0 as usize;
        inner.core.set_sample_rate(fmt.1 as f64);
        Ok(())
    }

    fn UnlockForProcess(&self) -> windows_core::Result<()> {
        Ok(())
    }
}

impl IAudioSystemEffects_Impl for WibeEqApo_Impl {}

impl IAudioSystemEffects2_Impl for WibeEqApo_Impl {
    fn GetEffectsList(
        &self,
        ppeffectsids: *mut *mut GUID,
        pnumeffects: *mut u32,
        _eventhandle: windows::Win32::Foundation::HANDLE,
    ) -> windows_core::Result<()> {
        if ppeffectsids.is_null() || pnumeffects.is_null() {
            return Err(windows_core::Error::new(E_POINTER, "null out"));
        }
        let size = size_of::<GUID>();
        let mem = unsafe { CoTaskMemAlloc(size) } as *mut GUID;
        if mem.is_null() {
            return Err(windows_core::Error::new(E_OUTOFMEMORY, "CoTaskMemAlloc"));
        }
        unsafe {
            *mem = CLSID_WIBEEQ_SFX;
            *ppeffectsids = mem;
            *pnumeffects = 1;
        }
        Ok(())
    }
}

impl IAudioProcessingObjectRT_Impl for WibeEqApo_Impl {
    fn APOProcess(
        &self,
        num_in: u32,
        inputs: *const *const APO_CONNECTION_PROPERTY,
        num_out: u32,
        outputs: *mut *mut APO_CONNECTION_PROPERTY,
    ) {
        if num_in != 1 || num_out != 1 || inputs.is_null() || outputs.is_null() {
            return;
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let pin = unsafe { &**inputs };
            let pout = unsafe { &mut **outputs };
            let frames = pin.u32ValidFrameCount as usize;
            let channels = self.inner().channels.max(1);
            let samples = frames * channels;
            if samples == 0 || pin.pBuffer == 0 || pout.pBuffer == 0 {
                pout.u32ValidFrameCount = pin.u32ValidFrameCount;
                pout.u32BufferFlags = pin.u32BufferFlags;
                return;
            }
            let in_buf = pin.pBuffer as *const f32;
            let out_buf = pout.pBuffer as *mut f32;
            if in_buf != out_buf {
                unsafe { std::ptr::copy_nonoverlapping(in_buf, out_buf, samples) };
            }
            let buf = unsafe { std::slice::from_raw_parts_mut(out_buf, samples) };
            self.inner().core.process_interleaved(buf, channels, &self.slot);
            pout.u32ValidFrameCount = pin.u32ValidFrameCount;
            pout.u32BufferFlags = pin.u32BufferFlags;
        }));
        let _ = result;
    }

    fn CalcInputFrames(&self, output_frame_count: u32) -> u32 {
        output_frame_count
    }

    fn CalcOutputFrames(&self, input_frame_count: u32) -> u32 {
        input_frame_count
    }
}

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: windows_core::Ref<'_, windows_core::IUnknown>,
        riid: *const GUID,
        ppv: *mut *mut core::ffi::c_void,
    ) -> windows_core::Result<()> {
        unsafe {
            if ppv.is_null() || riid.is_null() {
                return Err(windows_core::Error::new(E_POINTER, "null out"));
            }
            *ppv = core::ptr::null_mut();
            // ВАЖНО: audiodg создаёт SFX-APO агрегированным (pUnkOuter != null,
            // riid = IUnknown). Полноценная агрегация (non-delegating IUnknown +
            // делегирование AddRef/Release/QI внешнему объекту) пока не реализована;
            // наивный возврат внутреннего IUnknown роняет audiodg (0xc0000005).
            // До её реализации отклоняем агрегацию — объект не создаётся, но и не
            // попадает в аудио-граф, поэтому audiodg остаётся стабилен.
            if outer.as_ref().is_some() {
                return Err(windows_core::Error::new(CLASS_E_NOAGGREGATION, "aggregation not supported yet"));
            }
            let obj = WibeEqApo::new().into_object();
            let wanted = *riid;
            let raw = if wanted == windows_core::IUnknown::IID {
                abi_of(obj.to_interface::<windows_core::IUnknown>())
            } else if wanted == IAudioProcessingObject::IID {
                abi_of(obj.to_interface::<IAudioProcessingObject>())
            } else if wanted == IAudioProcessingObjectConfiguration::IID {
                abi_of(obj.to_interface::<IAudioProcessingObjectConfiguration>())
            } else if wanted == IAudioProcessingObjectRT::IID {
                abi_of(obj.to_interface::<IAudioProcessingObjectRT>())
            } else {
                core::ptr::null_mut()
            };
            if raw.is_null() {
                Err(windows_core::Error::new(E_NOINTERFACE, "unsupported iid"))
            } else {
                *ppv = raw;
                Ok(())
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
    ppv: *mut *mut core::ffi::c_void,
) -> HRESULT {
    unsafe {
        if ppv.is_null() || riid.is_null() || rclsid.is_null() {
            return E_POINTER;
        }
        *ppv = core::ptr::null_mut();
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
    if LIVE_OBJECTS.load(Ordering::Relaxed) == 0 {
        S_OK
    } else {
        S_FALSE
    }
}
