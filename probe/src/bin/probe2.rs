// Generic APO probe: load arbitrary APO DLL/CLSID and report COM behavior.
// Usage: probe2 <dll-path> <clsid-32hex>
// Questions answered: does the factory support aggregation? which interfaces
// does the object answer to (APO/SFX1/SFX2/CONF/RT)? registration properties.

use core::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

use windows::Win32::Foundation::{HANDLE, HMODULE};
use windows::Win32::Media::Audio::Apo::{
    APO_REG_PROPERTIES, IAudioProcessingObject, IAudioProcessingObjectConfiguration,
    IAudioProcessingObjectRT, IAudioProcessingObject_Vtbl, IAudioSystemEffects2,
    IAudioSystemEffects2_Vtbl,
};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Vtbl};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_WITH_ALTERED_SEARCH_PATH,
};
use windows_core::{GUID, HRESULT, Interface, IUnknown, IUnknown_Vtbl, PCSTR, PCWSTR};

const IID_SFX1: GUID = GUID::from_u128(0x5fa0_0f27_add6_499a_8a9d_6b98_521f_a75b);
const IID_SFX2: GUID = IAudioSystemEffects2::IID;

static INNER: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static OUTER_REFS: AtomicU32 = AtomicU32::new(1);

fn step(msg: &str) {
    println!("[p2] {msg}");
}
fn hr_str(hr: HRESULT) -> String {
    format!("0x{:08X}", hr.0 as u32)
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
fn parse_clsid(s: &str) -> Option<GUID> {
    let h: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if h.len() != 32 {
        return None;
    }
    let v = u128::from_str_radix(&h, 16).ok()?;
    Some(GUID::from_u128(v))
}

unsafe extern "system" fn outer_qi(this: *mut c_void, iid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    unsafe {
        if ppv.is_null() {
            return HRESULT(0x8000_4003u32 as i32);
        }
        let inner = INNER.load(Ordering::SeqCst);
        if inner.is_null() {
            *ppv = ptr::null_mut();
            return HRESULT(0x8000_4002u32 as i32);
        }
        if *iid == IUnknown::IID {
            *ppv = this;
            OUTER_REFS.fetch_add(1, Ordering::SeqCst);
            step("outer:QI(IUnknown) -> outer");
            return HRESULT(0);
        }
        let ndvt = *(inner as *const *const IUnknown_Vtbl);
        let hr = ((*ndvt).QueryInterface)(inner, iid, ppv);
        if hr.0 >= 0 {
            // контракт агрегации: каждой выданной наружу грани — кредит внешнему
            OUTER_REFS.fetch_add(1, Ordering::SeqCst);
        }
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

fn qi(obj: *mut c_void, iid: &GUID, name: &str) {
    unsafe {
        let vt = *(obj as *const *const IUnknown_Vtbl);
        let mut p: *mut c_void = ptr::null_mut();
        let hr = ((*vt).QueryInterface)(obj, iid, &mut p);
        step(&format!("QI {name} -> {} {}", hr_str(hr), if hr.0 >= 0 { "YES" } else { "no" }));
        if hr.0 >= 0 && !p.is_null() {
            let b = *(p as *const *const IUnknown_Vtbl);
            ((*b).Release)(p);
        }
    }
}

fn effects_list(obj: *mut c_void) {
    unsafe {
        let vt = *(obj as *const *const IUnknown_Vtbl);
        let mut sfx2: *mut c_void = ptr::null_mut();
        let hr = ((*vt).QueryInterface)(obj, &IID_SFX2, &mut sfx2);
        if hr.0 < 0 || sfx2.is_null() {
            step(&format!("effects_list: QI SFX2 -> {}", hr_str(hr)));
            return;
        }
        let svt = *(sfx2 as *const *const IAudioSystemEffects2_Vtbl);
        let mut ids: *mut GUID = ptr::null_mut();
        let mut count: u32 = 0;
        let hr = ((*svt).GetEffectsList)(sfx2, &mut ids, &mut count, HANDLE(ptr::null_mut()));
        step(&format!("GetEffectsList -> {} count={count} ids={ids:p}", hr_str(hr)));
        if hr.0 >= 0 && !ids.is_null() {
            for i in 0..(count as usize).min(8) {
                step(&format!("  effect[{i}] = {:?}", *ids.add(i)));
            }
        }
        let b = *(sfx2 as *const *const IUnknown_Vtbl);
        ((*b).Release)(sfx2);
    }
}

unsafe fn probe_object(obj: *mut c_void, tag: &str) {
    unsafe {
        step(&format!("--- probing {tag} object at {obj:p} ---"));
        qi(obj, &IAudioProcessingObject::IID, "IAudioProcessingObject");
        qi(obj, &IID_SFX1, "IAudioSystemEffects(SFX1)");
        qi(obj, &IID_SFX2, "IAudioSystemEffects2(SFX2)");
        qi(obj, &IAudioProcessingObjectConfiguration::IID, "Configuration");
        qi(obj, &IAudioProcessingObjectRT::IID, "RT");
        effects_list(obj);

        let vt = *(obj as *const *const IUnknown_Vtbl);
        let mut apo: *mut c_void = ptr::null_mut();
        let hr = ((*vt).QueryInterface)(obj, &IAudioProcessingObject::IID, &mut apo);
        if hr.0 >= 0 {
            let avt = *(apo as *const *const IAudioProcessingObject_Vtbl);
            let mut props: *mut APO_REG_PROPERTIES = ptr::null_mut();
            let hr = ((*avt).GetRegistrationProperties)(apo, &mut props);
            step(&format!("GetRegistrationProperties -> {}", hr_str(hr)));
            if hr.0 >= 0 && !props.is_null() {
                let p = &*props;
                step(&format!(
                    "  flags={} ifaces={} minIn={} maxIn={} maxInst={}",
                    p.Flags.0, p.u32NumAPOInterfaces, p.u32MinInputConnections,
                    p.u32MaxInputConnections, p.u32MaxInstances
                ));
                let n = (p.u32NumAPOInterfaces as usize).min(8);
                let list = &raw const p.iidAPOInterfaceList as *const GUID;
                for i in 0..n {
                    let g = *list.add(i);
                    step(&format!("  iface[{i}] = {g:?}"));
                }
            }
            let b = *(apo as *const *const IUnknown_Vtbl);
            ((*b).Release)(apo);
        }
    }
}

unsafe fn run(dll_path: &str, clsid: GUID) -> Result<(), String> {
    unsafe {
        let path = wide(dll_path);
        let lib: HMODULE = LoadLibraryExW(PCWSTR(path.as_ptr()), None, LOAD_WITH_ALTERED_SEARCH_PATH)
            .map_err(|e| format!("LoadLibraryExW: {e}"))?;
        step("dll loaded");

        let proc: unsafe extern "system" fn() -> isize =
            match GetProcAddress(lib, PCSTR(b"DllGetClassObject\0".as_ptr())) {
                Some(p) => p,
                None => return Err("no DllGetClassObject".into()),
            };
        let get_class: unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(proc);

        let mut factory: *mut c_void = ptr::null_mut();
        let hr = get_class(&clsid, &IClassFactory::IID, &mut factory);
        step(&format!("DllGetClassObject -> {} factory={factory:p}", hr_str(hr)));
        if hr.0 < 0 {
            return Err("DllGetClassObject failed".into());
        }
        let fvt = *(factory as *const *const IClassFactory_Vtbl);

        // non-aggregated
        let mut obj: *mut c_void = ptr::null_mut();
        let hr = ((*fvt).CreateInstance)(factory, ptr::null_mut(), &IUnknown::IID, &mut obj);
        step(&format!("CreateInstance(aggregated=false) -> {} obj={obj:p}", hr_str(hr)));
        if hr.0 >= 0 && !obj.is_null() {
            probe_object(obj, "plain");
            let b = *(obj as *const *const IUnknown_Vtbl);
            ((*b).Release)(obj);
            step("plain object released");
        }

        // aggregated with fake outer
        let outer = FakeOuter { vtbl: &OUTER_VTBL };
        let outer_ptr = &outer as *const FakeOuter as *mut c_void;
        let mut nd: *mut c_void = ptr::null_mut();
        let hr = ((*fvt).CreateInstance)(factory, outer_ptr, &IUnknown::IID, &mut nd);
        step(&format!("CreateInstance(aggregated=true) -> {} nd={nd:p}", hr_str(hr)));
        if hr.0 >= 0 && !nd.is_null() {
            INNER.store(nd, Ordering::SeqCst);
            step(&format!("returned pointer == outer: {}", nd == outer_ptr));
            // engine asks the aggregate for SFX2 right after creation
            qi(outer_ptr, &IID_SFX2, "aggregate SFX2");
            qi(outer_ptr, &IID_SFX1, "aggregate SFX1");
            effects_list(outer_ptr);
            let ndvt = *(nd as *const *const IUnknown_Vtbl);
            ((*ndvt).Release)(nd);
            INNER.store(ptr::null_mut(), Ordering::SeqCst);
            step(&format!("outer refs left: {}", OUTER_REFS.load(Ordering::SeqCst)));
        }

        let b = *(factory as *const *const IUnknown_Vtbl);
        ((*b).Release)(factory);
        Ok(())
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("usage: probe2 <dll-path> <clsid-32hex>");
        std::process::exit(2);
    }
    let clsid = match parse_clsid(&args[2]) {
        Some(g) => g,
        None => {
            eprintln!("bad clsid");
            std::process::exit(2);
        }
    };
    match unsafe { run(&args[1], clsid) } {
        Ok(()) => step("done"),
        Err(e) => {
            step(&format!("ERROR: {e}"));
            std::process::exit(1);
        }
    }
}
