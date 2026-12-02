// Offline harness: mimics audiodg's COM aggregation path against wibeeq_apo.dll
// in a separate process, so a fault cannot take down audiosrv.
//
// Usage: wibeeq-probe [path-to-dll]

use core::ffi::c_void;
use std::ffi::OsString;
use std::ptr;
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

use windows::Win32::Foundation::{HANDLE, HMODULE};
use windows::Win32::Media::Audio::Apo::{
    APO_CONNECTION_BUFFER_TYPE, APO_CONNECTION_DESCRIPTOR, APO_CONNECTION_PROPERTY,
    APO_REG_PROPERTIES, BUFFER_VALID, IAudioMediaType, IAudioProcessingObject,
    IAudioProcessingObjectConfiguration, IAudioProcessingObjectConfiguration_Vtbl,
    IAudioProcessingObjectRT, IAudioProcessingObjectRT_Vtbl, IAudioProcessingObject_Vtbl,
    IAudioSystemEffects2, IAudioSystemEffects2_Vtbl,
};
use windows::Win32::System::Com::{CoInitializeEx, IClassFactory, IClassFactory_Vtbl, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_core::{GUID, HRESULT, Interface, IUnknown, IUnknown_Vtbl, PCSTR, PCWSTR};

const CLSID_WIBEEQ: GUID = GUID::from_u128(0x8b5a_7c3d_2f6e_4a91_b0d4_6e2f_8a5c_1d77);
const E_NOINTERFACE: HRESULT = HRESULT(0x8000_4002u32 as i32);

static INNER: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static OUTER_REFS: AtomicU32 = AtomicU32::new(1);

fn step(msg: &str) {
    println!("[probe] {msg}");
}
fn hr_str(hr: HRESULT) -> String {
    format!("0x{:08X}", hr.0 as u32)
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

// ---- fake outer object, as audiodg provides ----
unsafe extern "system" fn outer_qi(this: *mut c_void, iid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    unsafe {
        if ppv.is_null() {
            return HRESULT(0x8000_4003u32 as i32); // E_POINTER
        }
        let inner = INNER.load(Ordering::SeqCst);
        if inner.is_null() {
            *ppv = ptr::null_mut();
            return E_NOINTERFACE;
        }
        // engine behavior: IUnknown stays with the outer, everything else goes to inner ND QI
        if *iid == IUnknown::IID {
            *ppv = this;
            OUTER_REFS.fetch_add(1, Ordering::SeqCst);
            step("outer:QI(IUnknown) -> outer");
            return HRESULT(0);
        }
        let ndvt = *(inner as *const *const IUnknown_Vtbl);
        let hr = ((*ndvt).QueryInterface)(inner, iid, ppv);
        step(&format!("outer:QI({:?}) -> {}", *iid, hr_str(hr)));
        hr
    }
}
unsafe extern "system" fn outer_addref(_this: *mut c_void) -> u32 {
    OUTER_REFS.fetch_add(1, Ordering::SeqCst) + 1
}
unsafe extern "system" fn outer_release(_this: *mut c_void) -> u32 {
    OUTER_REFS.fetch_sub(1, Ordering::SeqCst) - 1
}

static OUTER_VTBL: IUnknown_Vtbl = IUnknown_Vtbl {
    QueryInterface: outer_qi,
    AddRef: outer_addref,
    Release: outer_release,
};

#[repr(C)]
struct FakeOuter {
    vtbl: *const IUnknown_Vtbl,
}

fn check(name: &str, hr: HRESULT) -> bool {
    if hr.0 >= 0 {
        true
    } else {
        println!("[probe] !! {name} failed: {}", hr_str(hr));
        false
    }
}

unsafe fn run(dll_path: &str) -> Result<(), String> {
    unsafe {
        step(&format!("dll: {dll_path}"));
        let path = wide(dll_path);
        let lib: HMODULE = LoadLibraryW(PCWSTR(path.as_ptr())).map_err(|e| format!("LoadLibraryW: {e}"))?;
        step("dll loaded");

        let proc: unsafe extern "system" fn() -> isize = match GetProcAddress(lib, PCSTR(b"DllGetClassObject\0".as_ptr())) {
            Some(p) => p,
            None => return Err("GetProcAddress: no DllGetClassObject".into()),
        };
        let get_class: unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(proc);

        let mut factory: *mut c_void = ptr::null_mut();
        step("DllGetClassObject(IClassFactory)");
        let hr = get_class(&CLSID_WIBEEQ, &IClassFactory::IID, &mut factory);
        if !check("DllGetClassObject", hr) {
            return Err("DllGetClassObject failed".into());
        }
        step(&format!("factory = {factory:p}"));

        let fvt = *(factory as *const *const IClassFactory_Vtbl);

        let outer = FakeOuter { vtbl: &OUTER_VTBL };
        let outer_ptr = &outer as *const FakeOuter as *mut c_void;

        let mut nd: *mut c_void = ptr::null_mut();
        step("CreateInstance(pUnkOuter=fake, riid=IUnknown)");
        let hr = ((*fvt).CreateInstance)(factory, outer_ptr, &IUnknown::IID, &mut nd);
        if !check("CreateInstance", hr) {
            return Err("CreateInstance failed".into());
        }
        INNER.store(nd, Ordering::SeqCst);
        step(&format!("inner ND IUnknown = {nd:p}"));

        let ndvt = *(nd as *const *const IUnknown_Vtbl);

        // identity: the returned pointer must be its own IUnknown
        let mut self_unk: *mut c_void = ptr::null_mut();
        let hr = ((*ndvt).QueryInterface)(nd, &IUnknown::IID, &mut self_unk);
        check("ND QI(IUnknown)", hr);
        step(&format!("ND QI(IUnknown) -> {self_unk:p} (same as inner: {})", self_unk == nd));
        if !self_unk.is_null() {
            ((*ndvt).Release)(self_unk);
        }

        // engine resolves APO interfaces through the inner ND QI
        let mut apo: *mut c_void = ptr::null_mut();
        step("QI(IAudioProcessingObject)");
        let hr = ((*ndvt).QueryInterface)(nd, &IAudioProcessingObject::IID, &mut apo);
        if !check("QI IAudioProcessingObject", hr) {
            return Err("needs IAudioProcessingObject".into());
        }

        let avt = *(apo as *const *const IAudioProcessingObject_Vtbl);

        // delegating identity: QI(IUnknown) on the facet must yield the outer
        let mut via_facet: *mut c_void = ptr::null_mut();
        let avt_base = *(apo as *const *const IUnknown_Vtbl);
        let hr = ((*avt_base).QueryInterface)(apo, &IUnknown::IID, &mut via_facet);
        check("facet QI(IUnknown)", hr);
        step(&format!(
            "facet QI(IUnknown) -> {via_facet:p} (outer {outer_ptr:p}, delegated to outer: {})",
            via_facet == outer_ptr
        ));
        if !via_facet.is_null() && via_facet != outer_ptr {
            ((*avt_base).Release)(via_facet);
        }

        let mut props: *mut APO_REG_PROPERTIES = ptr::null_mut();
        step("GetRegistrationProperties");
        let hr = ((*avt).GetRegistrationProperties)(apo, &mut props);
        if check("GetRegistrationProperties", hr) && !props.is_null() {
            let p = &*props;
            step(&format!(
                "props: clsid={:?} flags={} ifaces={}",
                p.clsid, p.Flags.0, p.u32NumAPOInterfaces
            ));
        }

        let mut latency: i64 = -1;
        step("GetLatency");
        let hr = ((*avt).GetLatency)(apo, &mut latency);
        check("GetLatency", hr);
        step(&format!("latency = {latency} (100ns units)"));

        // effects list (IAudioSystemEffects2), optional surface audiodg may call
        let mut sfx2: *mut c_void = ptr::null_mut();
        let hr = ((*ndvt).QueryInterface)(nd, &IAudioSystemEffects2::IID, &mut sfx2);
        if check("QI IAudioSystemEffects2", hr) {
            let svt = *(sfx2 as *const *const IAudioSystemEffects2_Vtbl);
            let mut ids: *mut GUID = ptr::null_mut();
            let mut count: u32 = 0;
            let hr = ((*svt).GetEffectsList)(sfx2, &mut ids, &mut count, HANDLE(ptr::null_mut()));
            check("GetEffectsList", hr);
            step(&format!("GetEffectsList: count={count}"));
        }

        step("Initialize(0, null)");
        let hr = ((*avt).Initialize)(apo, 0, ptr::null());
        if !check("Initialize", hr) {
            return Err("Initialize failed".into());
        }

        // input format negotiation exactly like the engine: no preference -> F32
        let mut in_fmt: *mut c_void = ptr::null_mut();
        step("IsInputFormatSupported(null, null)");
        let hr = ((*avt).IsInputFormatSupported)(apo, ptr::null_mut(), ptr::null_mut(), &mut in_fmt);
        if !check("IsInputFormatSupported", hr) {
            return Err("no F32 input format".into());
        }
        step(&format!("input format = {in_fmt:p}"));

        // now the same media type back as the "requested" format (format_of path)
        let mut in_fmt2: *mut c_void = ptr::null_mut();
        step("IsInputFormatSupported(null, returned F32)");
        let hr = ((*avt).IsInputFormatSupported)(apo, ptr::null_mut(), in_fmt, &mut in_fmt2);
        if check("IsInputFormatSupported(borrow)", hr) {
            step(&format!("borrow chain -> {in_fmt2:p}"));
            if !in_fmt2.is_null() && in_fmt2 != in_fmt {
                let ivt = *(in_fmt2 as *const *const IUnknown_Vtbl);
                ((*ivt).Release)(in_fmt2);
            }
        }

        let mut out_fmt: *mut c_void = ptr::null_mut();
        step("IsOutputFormatSupported(null, null)");
        let hr = ((*avt).IsOutputFormatSupported)(apo, ptr::null_mut(), ptr::null_mut(), &mut out_fmt);
        if check("IsOutputFormatSupported", hr) {
            step(&format!("output format = {out_fmt:p}"));
        }

        // LockForProcess: 1 external input, 1 external output, 480 frames
        let mut conf: *mut c_void = ptr::null_mut();
        step("QI(IAudioProcessingObjectConfiguration)");
        let hr = ((*ndvt).QueryInterface)(nd, &IAudioProcessingObjectConfiguration::IID, &mut conf);
        if !check("QI Configuration", hr) {
            return Err("needs Configuration".into());
        }
        let cvt = *(conf as *const *const IAudioProcessingObjectConfiguration_Vtbl);

        const FRAMES: usize = 480;
        let mt_wrapper: IAudioMediaType = std::mem::transmute_copy(&in_fmt);
        let desc_in = APO_CONNECTION_DESCRIPTOR {
            Type: APO_CONNECTION_BUFFER_TYPE(0),
            pBuffer: 0,
            u32MaxFrameCount: FRAMES as u32,
            pFormat: std::mem::ManuallyDrop::new(Some(mt_wrapper)),
            u32Signature: 0,
        };
        let mt_wrapper_out: IAudioMediaType = std::mem::transmute_copy(&out_fmt);
        let desc_out = APO_CONNECTION_DESCRIPTOR {
            Type: APO_CONNECTION_BUFFER_TYPE(0),
            pBuffer: 0,
            u32MaxFrameCount: FRAMES as u32,
            pFormat: std::mem::ManuallyDrop::new(Some(mt_wrapper_out)),
            u32Signature: 0,
        };
        let ins = [&desc_in as *const APO_CONNECTION_DESCRIPTOR];
        let outs = [&desc_out as *const APO_CONNECTION_DESCRIPTOR];
        step("LockForProcess(1 in, 1 out, 480 frames)");
        let hr = ((*cvt).LockForProcess)(conf, 1, ins.as_ptr(), 1, outs.as_ptr());
        if !check("LockForProcess", hr) {
            return Err("LockForProcess failed".into());
        }

        let mut rt: *mut c_void = ptr::null_mut();
        step("QI(IAudioProcessingObjectRT)");
        let hr = ((*ndvt).QueryInterface)(nd, &IAudioProcessingObjectRT::IID, &mut rt);
        if !check("QI RT", hr) {
            return Err("needs RT".into());
        }
        let rvt = *(rt as *const *const IAudioProcessingObjectRT_Vtbl);

        let frames_in = ((*rvt).CalcInputFrames)(rt, FRAMES as u32);
        let frames_out = ((*rvt).CalcOutputFrames)(rt, FRAMES as u32);
        step(&format!("CalcInputFrames={frames_in} CalcOutputFrames={frames_out}"));

        let mut inbuf: Vec<f32> = (0..FRAMES * 2)
            .map(|i| ((i as f32) * 0.05).sin() * 0.5)
            .collect();
        let mut outbuf: Vec<f32> = vec![0.0; FRAMES * 2];

        for pass in 0..3 {
            let mut pin = APO_CONNECTION_PROPERTY {
                pBuffer: inbuf.as_mut_ptr() as usize,
                u32ValidFrameCount: FRAMES as u32,
                u32BufferFlags: BUFFER_VALID,
                u32Signature: 0,
            };
            let mut pout = APO_CONNECTION_PROPERTY {
                pBuffer: outbuf.as_mut_ptr() as usize,
                u32ValidFrameCount: FRAMES as u32,
                u32BufferFlags: BUFFER_VALID,
                u32Signature: 0,
            };
            let ins_p = [&mut pin as *mut APO_CONNECTION_PROPERTY as *const APO_CONNECTION_PROPERTY];
            let mut outs_p = [&mut pout as *mut APO_CONNECTION_PROPERTY];
            step(&format!("APOProcess pass {pass}"));
            ((*rvt).APOProcess)(rt, 1, ins_p.as_ptr(), 1, outs_p.as_mut_ptr());
            let mut maxdiff = 0f32;
            for (a, b) in inbuf.iter().zip(outbuf.iter()) {
                maxdiff = maxdiff.max((a - b).abs());
            }
            let out_peak = outbuf.iter().fold(0f32, |m, v| m.max(v.abs()));
            let in_peak = inbuf.iter().fold(0f32, |m, v| m.max(v.abs()));
            step(&format!(
                "pass {pass}: in_peak={in_peak:.4} out_peak={out_peak:.4} max_diff={maxdiff:.6}"
            ));
            // keep signal moving
            for v in inbuf.iter_mut() {
                *v *= 0.99;
            }
        }

        step("UnlockForProcess");
        let hr = ((*cvt).UnlockForProcess)(conf);
        check("UnlockForProcess", hr);

        // release everything the way the engine would
        step("releasing interfaces");
        if !rt.is_null() {
            let b = *(rt as *const *const IUnknown_Vtbl);
            ((*b).Release)(rt);
        }
        if !conf.is_null() {
            let b = *(conf as *const *const IUnknown_Vtbl);
            ((*b).Release)(conf);
        }
        if !sfx2.is_null() {
            let b = *(sfx2 as *const *const IUnknown_Vtbl);
            ((*b).Release)(sfx2);
        }
        let b = *(apo as *const *const IUnknown_Vtbl);
        ((*b).Release)(apo);
        step("releasing inner ND IUnknown");
        ((*ndvt).Release)(nd);
        INNER.store(ptr::null_mut(), Ordering::SeqCst);
        step(&format!("outer refs left: {}", OUTER_REFS.load(Ordering::SeqCst)));

        Ok(())
    }
}

fn main() {
    let dll = std::env::args_os()
        .nth(1)
        .map(OsString::into_string)
        .transpose()
        .ok()
        .flatten()
        .unwrap_or_else(|| r"C:\Program Files\WibeEQ\wibeeq_apo.dll".to_string());

    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    match unsafe { run(&dll) } {
        Ok(()) => println!("[probe] OK"),
        Err(e) => {
            println!("[probe] FAILED: {e}");
            std::process::exit(1);
        }
    }
}
