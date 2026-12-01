//! COM-harness: загрузка wibeeq_apo.dll без реестра (LoadLibrary -> DllGetClassObject),
//! полный путь SFX APO: регистрация, формат, LockForProcess, APOProcess с пресетом +12 дБ.
use std::ffi::c_void;
use windows::Win32::Foundation::{S_FALSE, S_OK};
use windows::Win32::Media::Audio::Apo::{
    APO_CONNECTION_BUFFER_TYPE_ALLOCATED, APO_CONNECTION_DESCRIPTOR,
    APO_CONNECTION_PROPERTY, IAudioProcessingObject, IAudioProcessingObjectConfiguration,
    IAudioProcessingObjectRT,
};
use windows::Win32::System::Com::{CoTaskMemFree, IClassFactory};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::core::{s, Interface, HSTRING};
use wibeeq_apo::{CLSID_WIBEEQ_SFX, F32MediaType};
use wibeeq_common::{ensure_config_dir, save_preset};
use wibeeq_dsp::Preset;

type GetClassObjectFn = unsafe extern "system" fn(
    *const windows::core::GUID,
    *const windows::core::GUID,
    *mut *mut c_void,
) -> windows::core::HRESULT;
type CanUnloadFn = unsafe extern "system" fn() -> windows::core::HRESULT;

const FS: f64 = 48_000.0;
const FRAMES: u32 = 256;

fn rms(xs: &[f32]) -> f64 {
    (xs.iter().map(|x| (*x as f64).powi(2)).sum::<f64>() / xs.len() as f64).sqrt()
}

#[test]
fn com_harness_full_path() {
    // конфиг с пиком +12 дБ @ 1 кГц во временный каталог (WIBEEQ_CONFIG)
    let dir = std::env::temp_dir().join(format!("wibeeq_harness_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    unsafe {
        std::env::set_var("WIBEEQ_CONFIG", dir.join("config.json"));
    }
    ensure_config_dir().unwrap();

    let mut preset = Preset::default();
    preset.bands.push(wibeeq_dsp::Band::peak(1000.0, 12.0, 1.0));
    let ps = wibeeq_common::ParamSet::from_preset(&preset);
    assert!(
        ps.count == 1 && (ps.bands[0].gain_db - 12.0).abs() < 1e-9,
        "пресет не сконвертился в ParamSet: count={}, gain={}",
        ps.count,
        ps.bands[0].gain_db
    );
    save_preset(&preset).unwrap();

    unsafe {
        let dll = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../target/debug/wibeeq_apo.dll");
        let h = LoadLibraryW(&HSTRING::from(dll.to_str().unwrap()))
            .expect("LoadLibraryW wibeeq_apo.dll (нужен cargo build -p wibeeq-apo)");
        let proc = GetProcAddress(h, s!("DllGetClassObject")).expect("DllGetClassObject");
        let get_class_object: GetClassObjectFn = std::mem::transmute_copy(&proc);
        let proc2 = GetProcAddress(h, s!("DllCanUnloadNow")).expect("DllCanUnloadNow");
        let can_unload: CanUnloadFn = std::mem::transmute_copy(&proc2);

        let mut factory_ptr: *mut c_void = std::ptr::null_mut();
        let hr = get_class_object(&CLSID_WIBEEQ_SFX, &IClassFactory::IID, &mut factory_ptr);
        assert_eq!(hr, S_OK, "DllGetClassObject hr={}", hr.0);
        let factory: IClassFactory = IClassFactory::from_raw(factory_ptr);

        let obj: IAudioProcessingObject = factory.CreateInstance(None::<&windows::core::IUnknown>).unwrap();
        let cfg: IAudioProcessingObjectConfiguration = obj.cast().unwrap();
        let rt: IAudioProcessingObjectRT = obj.cast().unwrap();
        assert_eq!(can_unload(), S_FALSE, "объект жив -> DllCanUnloadNow S_FALSE");

        // регистрация
        let props = obj.GetRegistrationProperties().unwrap();
        assert_eq!((*props).clsid, CLSID_WIBEEQ_SFX);
        assert_eq!((*props).u32NumAPOInterfaces, 3);
        assert_eq!((*props).u32MinInputConnections, 1);
        assert_eq!((*props).u32MaxInputConnections, 1);
        assert_eq!((*props).u32MinOutputConnections, 1);
        assert_eq!((*props).u32MaxOutputConnections, 1);
        assert_eq!((*props).u32MaxInstances, u32::MAX);
        CoTaskMemFree(Some(props as *const c_void));

        obj.Initialize(&[]).unwrap();

        // LockForProcess: stereo 48 кГц float32
        let media = F32MediaType::create(2, FS as u32);
        let in_desc = APO_CONNECTION_DESCRIPTOR {
            Type: APO_CONNECTION_BUFFER_TYPE_ALLOCATED,
            pBuffer: 0,
            u32MaxFrameCount: FRAMES,
            pFormat: std::mem::ManuallyDrop::new(Some(media.clone())),
            u32Signature: 0,
        };
        let out_desc = APO_CONNECTION_DESCRIPTOR {
            Type: APO_CONNECTION_BUFFER_TYPE_ALLOCATED,
            pBuffer: 0,
            u32MaxFrameCount: FRAMES,
            pFormat: std::mem::ManuallyDrop::new(Some(media.clone())),
            u32Signature: 0,
        };
        let in_p: *const APO_CONNECTION_DESCRIPTOR = &in_desc;
        let out_p: *const APO_CONNECTION_DESCRIPTOR = &out_desc;
        cfg.LockForProcess(&[in_p], &[out_p]).unwrap();
        assert_eq!(obj.GetInputChannelCount().unwrap(), 2);

        // монитор-поток подхватывает конфиг (опрос <= 500 мс)
        std::thread::sleep(std::time::Duration::from_millis(1600));

        let n = FRAMES as usize * 2;
        let mut phase = 0usize;
        let mut in_buf = vec![0f32; n];
        let mut out_buf = vec![0f32; n];
        let mut last_ratio = 0.0;
        for block in 0..40 {
            for i in 0..FRAMES as usize {
                let v = (2.0 * std::f64::consts::PI * 1000.0 * phase as f64 / FS).sin() * 0.5;
                in_buf[2 * i] = v as f32;
                in_buf[2 * i + 1] = v as f32;
                phase += 1;
            }
            out_buf.iter_mut().for_each(|x| *x = 0.0);
            let in_prop = APO_CONNECTION_PROPERTY {
                pBuffer: in_buf.as_mut_ptr() as usize,
                u32ValidFrameCount: FRAMES,
                u32BufferFlags: Default::default(),
                u32Signature: 0,
            };
            let mut out_prop = APO_CONNECTION_PROPERTY {
                pBuffer: out_buf.as_mut_ptr() as usize,
                u32ValidFrameCount: 0,
                u32BufferFlags: Default::default(),
                u32Signature: 0,
            };
            let in_ptrs = [&in_prop as *const APO_CONNECTION_PROPERTY];
            let mut out_ptrs = [&mut out_prop as *mut APO_CONNECTION_PROPERTY];
            rt.APOProcess(1, in_ptrs.as_ptr(), 1, out_ptrs.as_mut_ptr());
            assert_eq!(out_prop.u32ValidFrameCount, FRAMES);
            if block == 39 {
                last_ratio = rms(&out_buf) / rms(&in_buf);
            }
        }
        let expected = 10f64.powf(12.0 / 20.0);
        assert!(
            (last_ratio / expected - 1.0).abs() < 0.08,
            "ratio {last_ratio}, expected {expected}"
        );

        cfg.UnlockForProcess().unwrap();
        drop(rt);
        drop(cfg);
        drop(obj);
        drop(factory);
        assert_eq!(can_unload(), S_OK, "после drop всех ссылок -> S_OK");
    }
}
