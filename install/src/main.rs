//! WibeEQ installer: регистрация SFX APO на выбранном аудио-эндпоинте.
//!
//! Команды:
//!   list                     — показать render-эндпоинты
//!   status                   — что установлено
//!   diag                     — отчёт wibeeq_diag.txt (без админ-прав)
//!   install --endpoint GUID  — установить APO (сам запросит UAC)
//!   uninstall                — полный откат по журналу (сам запросит UAC)
//!
//! Безопасность: все изменения пишутся в журнал %ProgramData%\WibeEQ\uninstall.json,
//! uninstall восстанавливает прежнее состояние (включая удалённые значения реестра).
//! Аудио-служба перезапускается только с флагом --restart-audio.

use std::io::{self, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use winreg::enums::*;
use winreg::RegKey;

use wibeeq_common::{CLSID_STR, RENDER_KEY, SFX_PKEY_NAME};

const FRIENDLY_NAME_PKEY: &str = "{a45c254e-df1c-4efd-8020-67d146a850e0},14";
const APP_DIR_NAME: &str = "WibeEQ";
const DLL_NAME: &str = "wibeeq_apo.dll";
const JOURNAL_NAME: &str = "uninstall.json";

/// Прежнее значение SFX-ключа: одиночная строка (REG_SZ) или список (REG_MULTI_SZ).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(untagged)]
enum FxValue {
    One(String),
    Many(Vec<String>),
}

impl FxValue {
    fn entries(&self) -> Vec<String> {
        match self {
            FxValue::One(s) => vec![s.clone()],
            FxValue::Many(v) => v.clone(),
        }
    }
}

/// Читает значение FxProperties, поддерживая оба типа (REG_SZ и REG_MULTI_SZ).
fn read_fx_value(key: &RegKey) -> Option<FxValue> {
    if let Ok(v) = key.get_value::<Vec<String>, _>(SFX_PKEY_NAME) {
        return Some(FxValue::Many(v));
    }
    key.get_value::<String, _>(SFX_PKEY_NAME).ok().map(FxValue::One)
}

#[derive(Serialize, Deserialize, Default, Debug, PartialEq)]
struct FxBackup {
    /// Полный путь ключа FxProperties.
    key_path: String,
    /// Ключ создан нами (тогда при откате удаляем целиком).
    key_created: bool,
    /// Прежнее значение SFX PKEY (None — значения не было).
    old_value: Option<FxValue>,
}

#[derive(Serialize, Deserialize, Default, Debug, PartialEq)]
struct Journal {
    endpoint: String,
    dll_path: String,
    /// Каталоги, созданные нами (удаляются при откате, если пусты).
    created_dirs: Vec<String>,
    /// CLSID-ключ создан нами (иначе восстанавливаем старые значения).
    com_key_created: bool,
    com_old_server: Option<String>,
    fx: Option<FxBackup>,
    config_created: bool,
    /// Прежнее значение DisableProtectedAudioDG (None = отсутствовало → удалить при откате).
    #[serde(default)]
    protected_dg_old: Option<u32>,
    /// Ключ AudioEngine\AudioProcessingObjects\{CLSID} создан нами (удаляется при откате).
    #[serde(default)]
    apo_engine_key_created: bool,
    installed_unix: u64,
}

fn program_data() -> PathBuf {
    PathBuf::from(std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into()))
        .join(APP_DIR_NAME)
}

fn program_files_app_dir() -> PathBuf {
    PathBuf::from(std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into()))
        .join(APP_DIR_NAME)
}

fn journal_path() -> PathBuf {
    program_data().join(JOURNAL_NAME)
}

fn load_journal() -> Option<Journal> {
    std::fs::read(journal_path())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
}

fn save_journal(j: &Journal) -> io::Result<()> {
    std::fs::create_dir_all(program_data())?;
    let tmp = journal_path().with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(j).unwrap())?;
    std::fs::rename(&tmp, journal_path())
}

/// Приводит GUID к виду {XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}; None если мусор.
fn normalize_guid(input: &str) -> Option<String> {
    let hex: String = input
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .collect::<String>()
        .to_ascii_uppercase();
    if hex.len() != 32 {
        return None;
    }
    let (a, rest) = hex.split_at(8);
    let (b, rest) = rest.split_at(4);
    let (c, rest) = rest.split_at(4);
    let (d, e) = rest.split_at(4);
    Some(format!("{{{a}-{b}-{c}-{d}-{e}}}"))
}

fn find_dll(explicit: Option<&str>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        let p = PathBuf::from(p);
        return p.is_file().then_some(p);
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let candidates = [
        dir.join(DLL_NAME),
        dir.join("../").join(DLL_NAME),
        dir.join("../../target/release").join(DLL_NAME),
        dir.join("../../target/debug").join(DLL_NAME),
        dir.join("../../../target/release").join(DLL_NAME),
        dir.join("../../../target/debug").join(DLL_NAME),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

struct Endpoint {
    guid: String,
    name: String,
    state: u32,
    sfx: Option<String>,
}

fn state_str(state: u32) -> &'static str {
    match state & 0xF {
        1 => "ACTIVE",
        2 => "DISABLED",
        4 => "NOTPRESENT",
        8 => "UNPLUGGED",
        _ => "UNKNOWN",
    }
}

fn list_endpoints() -> io::Result<Vec<Endpoint>> {
    let render = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(RENDER_KEY, KEY_READ)?;
    let mut out = Vec::new();
    for key in render.enum_keys() {
        let Ok(guid) = key else { continue };
        let Ok(ep) = render.open_subkey_with_flags(&guid, KEY_READ) else {
            continue;
        };
        let state: u32 = ep.get_value("DeviceState").unwrap_or(0);
        let name = ep
            .open_subkey_with_flags("Properties", KEY_READ)
            .and_then(|p| p.get_value::<String, _>(FRIENDLY_NAME_PKEY))
            .unwrap_or_else(|_| "(имя недоступно)".into());
        let sfx = ep
            .open_subkey_with_flags("FxProperties", KEY_READ)
            .ok()
            .and_then(|f| read_fx_value(&f))
            .map(|v| v.entries().join(";"));
        out.push(Endpoint { guid, name, state, sfx });
    }
    out.sort_by(|a, b| a.state.cmp(&b.state).then(a.name.cmp(&b.name)));
    Ok(out)
}

fn print_endpoints() {
    match list_endpoints() {
        Ok(eps) => {
            for (i, e) in eps.iter().enumerate() {
                println!(
                    "[{i:>2}] {} {:<10} {}  SFX={}",
                    e.guid,
                    state_str(e.state),
                    e.name,
                    e.sfx.as_deref().unwrap_or("-")
                );
            }
        }
        Err(err) => eprintln!("Не удалось прочитать эндпоинты: {err}"),
    }
}

// ---------- Повышение прав (UAC) ----------

fn wstr(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn is_admin() -> bool {
    unsafe { windows::Win32::UI::Shell::IsUserAnAdmin().as_bool() }
}

fn quote_arg(a: &str) -> String {
    if !a.contains([' ', '\t', '"']) {
        return a.to_string();
    }
    let mut out = String::from("\"");
    for c in a.chars() {
        if c == '"' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// Перезапускает себя с теми же аргументами через UAC ("runas").
/// true = повышенный экземпляр запущен, родителю пора выходить.
fn try_elevate(args: &[String]) -> bool {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let exe = match std::env::current_exe() {
        Ok(p) => p.to_string_lossy().into_owned(),
        Err(e) => {
            eprintln!("не удалось определить путь exe: {e}");
            return false;
        }
    };
    let params = args.iter().map(|a| quote_arg(a)).collect::<Vec<_>>().join(" ");
    let (verb, file, par) = (wstr("runas"), wstr(&exe), wstr(&params));
    let rc = unsafe {
        ShellExecuteW(
            None,
            windows::core::PCWSTR(verb.as_ptr()),
            windows::core::PCWSTR(file.as_ptr()),
            windows::core::PCWSTR(par.as_ptr()),
            windows::core::PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (rc.0 as isize) <= 32 {
        eprintln!("повышение прав не выполнено (код {}).", rc.0 as isize);
        eprintln!(
            "Запустите wibeeq-install.exe правой кнопкой -> \"Запуск от имени администратора\"."
        );
        return false;
    }
    true
}

/// Даёт прочитать вывод повышенного экземпляра, запущенного в новом окне.
fn pause() {
    println!();
    println!("Нажмите Enter, чтобы закрыть окно...");
    let mut line = String::new();
    let _ = io::stdin().read_line(&mut line);
}

// ---------- Диагностика (работает без прав администратора) ----------

/// winreg отдаёт сырые байты: строки — UTF-16LE, DWORD — 4 байта LE.
fn fmt_reg_v(v: &winreg::RegValue) -> String {
    use winreg::enums::{REG_DWORD, REG_EXPAND_SZ, REG_MULTI_SZ, REG_SZ};
    match &v.vtype {
        REG_SZ | REG_EXPAND_SZ | REG_MULTI_SZ => {
            let units: Vec<u16> = v
                .bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            String::from_utf16_lossy(&units)
                .trim_end_matches('\0')
                .replace('\0', "; ")
        }
        REG_DWORD if v.bytes.len() == 4 => {
            u32::from_le_bytes([v.bytes[0], v.bytes[1], v.bytes[2], v.bytes[3]]).to_string()
        }
        t => format!("<{} байт, тип {:?}>", v.bytes.len(), t),
    }
}

fn dump_key(out: &mut String, hklm: &RegKey, path: &str) {
    use std::fmt::Write as _;
    let _ = writeln!(out, "\n[{path}]");
    match hklm.open_subkey_with_flags(path, KEY_READ) {
        Ok(k) => {
            let mut count = 0;
            for item in k.enum_values() {
                let Ok((name, v)) = item else { continue };
                let name = if name.is_empty() {
                    "(default)".to_string()
                } else {
                    name
                };
                let _ = writeln!(out, "  {name} = {}", fmt_reg_v(&v));
                count += 1;
            }
            if count == 0 {
                let _ = writeln!(out, "  (значений нет)");
            }
        }
        Err(e) => {
            let _ = writeln!(out, "  <нет доступа: {e}>");
        }
    }
}

fn audiodg_pid() -> Option<u32> {
    let out = std::process::Command::new("tasklist")
        .args(["/fi", "IMAGENAME eq audiodg.exe", "/fo", "csv", "/nh"])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text
        .lines()
        .find(|l| l.to_ascii_lowercase().contains("audiodg"))?;
    line.split(',')
        .nth(1)?
        .trim()
        .trim_matches('"')
        .parse()
        .ok()
}

/// Уровень защиты процесса (PPL). 0 = не защищён; иначе DLL без подписи
/// не загрузится. None = нет доступа (что само по себе намекает на PPL).
fn protection_level(pid: u32) -> Option<u32> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        GetProcessInformation, OpenProcess, PROCESS_PROTECTION_LEVEL_INFORMATION,
        PROCESS_QUERY_LIMITED_INFORMATION, ProcessProtectionLevelInfo,
    };
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut info = PROCESS_PROTECTION_LEVEL_INFORMATION { ProtectionLevel: windows::Win32::System::Threading::PROCESS_PROTECTION_LEVEL(0) };
        let r = GetProcessInformation(
            h,
            ProcessProtectionLevelInfo,
            &mut info as *mut _ as *mut core::ffi::c_void,
            std::mem::size_of::<PROCESS_PROTECTION_LEVEL_INFORMATION>() as u32,
        );
        let _ = CloseHandle(h);
        r.ok().map(|_| info.ProtectionLevel.0)
    }
}

/// Последние события 1000/1001 журнала Application с участием audiodg
/// (падения процесса / отчёты WER). Кодировка вывода cp866, но имена
/// модулей и PID — ASCII, этого достаточно для разбора.
fn crash_events(out: &mut String) {
    use std::fmt::Write as _;
    let _ = writeln!(out, "\nжурнал Windows (события о падении audiodg):");
    let mut any = false;
    let mut errors = Vec::new();
    for q in ["*[System[(EventID=1000)]]", "*[System[(EventID=1001)]]"] {
        let res = std::process::Command::new("wevtutil")
            .args([
                "qe",
                "Application",
                &format!("/q:{q}"),
                "/c:10",
                "/rd:true",
                "/f:text",
            ])
            .output();
        match res {
            Ok(o) => {
                let text = format!(
                    "{}{}",
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                );
                let mut cur = String::new();
                for line in text.lines().chain(std::iter::once("")) {
                    if line.trim().is_empty() {
                        if cur.to_ascii_lowercase().contains("audiodg") {
                            any = true;
                            let snippet: String = cur.chars().take(900).collect();
                            let _ = writeln!(out, "---\n{}", snippet.trim_end());
                        }
                        cur.clear();
                    } else {
                        cur.push_str(line);
                        cur.push('\n');
                    }
                }
            }
            Err(e) => errors.push(e.to_string()),
        }
    }
    if !any {
        let _ = writeln!(
            out,
            "  событий о падении audiodg не найдено{}",
            if errors.is_empty() {
                String::new()
            } else {
                format!(" (ошибки чтения журнала: {})", errors.join("; "))
            }
        );
    }
}

fn diag(trace: bool) {
    use std::fmt::Write as _;
    let mut out = String::new();
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);

    let _ = writeln!(out, "WibeEQ diag v{}", env!("CARGO_PKG_VERSION"));
    let _ = writeln!(
        out,
        "exe: {}",
        std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|e| format!("<{e}>"))
    );
    let _ = writeln!(
        out,
        "cwd: {}",
        std::env::current_dir()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|e| format!("<{e}>"))
    );
    let _ = writeln!(out, "admin: {}", is_admin());
    let unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let _ = writeln!(out, "time(unix): {unix}");

    if let Ok(os) =
        hklm.open_subkey_with_flags(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion", KEY_READ)
    {
        let get_s = |n: &str| os.get_value::<String, _>(n).unwrap_or_default();
        let build_num: u32 = get_s("CurrentBuild").parse().unwrap_or(0);
        let _ = writeln!(
            out,
            "OS: {} {} (build {}.{})",
            get_s("ProductName"),
            get_s("DisplayVersion"),
            get_s("CurrentBuild"),
            os.get_value::<u32, _>("UBR").unwrap_or(0)
        );
        if build_num >= 22000 {
            let _ = writeln!(
                out,
                "  ВНИМАНИЕ: Windows 11. Если APO не грузится (нет apo_loaded.txt / apo.log при звуке),\n  \
                 вероятная причина — защищённый audiodg: на части сборок Win11 флаг\n  \
                 DisableProtectedAudioDG игнорируется, и неподписанная DLL не загружается."
            );
        }
    }

    if trace {
        let flag = program_data().join("trace_on");
        match std::fs::write(&flag, "diag: подробная трассировка APO -> trace.txt\n") {
            Ok(()) => println!("Трассировка включена: {}\n", flag.display()),
            Err(e) => eprintln!("не удалось включить трассировку: {e}\n"),
        }
    }

    let _ = writeln!(out, "\nфайлы:");
    for p in [
        wibeeq_common::config_path(),
        journal_path(),
        program_data().join("apo_loaded.txt"),
        program_data().join("apo_create.txt"),
        program_data().join("apo_classobject.txt"),
        program_data().join("apo.log"),
        program_data().join("trace_on"),
        program_data().join("trace.txt"),
    ] {
        let info = match std::fs::metadata(&p) {
            Ok(m) => format!("{} байт", m.len()),
            Err(e) => format!("нет ({e})"),
        };
        let _ = writeln!(out, "  {}: {info}", p.display());
    }
    if program_data().join("apo_loaded.txt").exists() {
        let _ = writeln!(
            out,
            "  => APO загружался в audiodg (маркер есть). Статус обработки — смотрите apo.log."
        );
    } else {
        let _ = writeln!(
            out,
            "  => apo_loaded.txt нет: APO ни разу не загружался после установки.\n  \
             Если apo.log тоже нет — DLL вообще не попадала в audiodg (PPL/подпись/маршрут)."
        );
    }

    match load_journal() {
        Some(j) => {
            let _ = writeln!(out, "\nжурнал: эндпоинт {} -> {}", j.endpoint, j.dll_path);
            if let Some(fx) = &j.fx {
                let _ = writeln!(
                    out,
                    "  fx: {} (ключ создан: {}, было: {:?})",
                    fx.key_path, fx.key_created, fx.old_value
                );
            }
            let _ = writeln!(out, "  protected_dg_old: {:?}", j.protected_dg_old);
        }
        None => {
            let _ = writeln!(out, "\nжурнал: отсутствует");
        }
    }
    let preset = wibeeq_common::load_preset();
    let _ = writeln!(
        out,
        "конфиг: bypass={} preamp={} полос={}",
        preset.bypass,
        preset.preamp_db,
        preset.bands.len()
    );

    dump_key(
        &mut out,
        &hklm,
        &format!(r"SOFTWARE\Classes\CLSID\{CLSID_STR}\InprocServer32"),
    );
    dump_key(
        &mut out,
        &hklm,
        &format!(r"SOFTWARE\Classes\AudioEngine\AudioProcessingObjects\{CLSID_STR}"),
    );
    dump_key(&mut out, &hklm, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Audio");

    let eps = list_endpoints();
    let _ = writeln!(out, "\nэндпоинты (render):");
    match &eps {
        Ok(list) => {
            for e in list {
                let _ = writeln!(
                    out,
                    "  {} {:<10} {} SFX={}",
                    e.guid,
                    state_str(e.state),
                    e.name,
                    e.sfx.as_deref().unwrap_or("-")
                );
            }
        }
        Err(e) => {
            let _ = writeln!(out, "  <ошибка: {e}>");
        }
    }
    let default_ep = default_render_endpoint();
    let _ = writeln!(
        out,
        "эндпоинт по умолчанию: {}",
        default_ep.as_deref().unwrap_or("<не определён>")
    );
    if let Some(ep) = &default_ep {
        dump_key(
            &mut out,
            &hklm,
            &format!("{RENDER_KEY}\\{ep}\\FxProperties"),
        );
    }
    if let Ok(list) = &eps {
        for e in list.iter().filter(|e| {
            e.sfx.is_some() && !default_ep.as_deref().is_some_and(|d| d.eq_ignore_ascii_case(&e.guid))
        }) {
            dump_key(
                &mut out,
                &hklm,
                &format!("{RENDER_KEY}\\{}\\FxProperties", e.guid),
            );
        }
    }

    let _ = writeln!(out, "\nслужбы:");
    match std::process::Command::new("sc")
        .args(["query", "audiosrv"])
        .output()
    {
        Ok(o) => {
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            );
            let mut found = false;
            // sc.exe локализован (cp866), но код состояния — ASCII-токен:
            // 1 STOPPED / 2 START_PENDING / 4 RUNNING / 3 STOP_PENDING.
            for line in text.lines().filter(|l| {
                let u = l.to_ascii_uppercase();
                ["STOPPED", "STOP_PENDING", "START_PENDING", "RUNNING", "PAUSED"]
                    .iter()
                    .any(|w| u.contains(w))
            }) {
                let _ = writeln!(out, "  sc audiosrv: {}", line.trim());
                found = true;
            }
            if !found {
                let _ = writeln!(out, "  sc audiosrv: <пусто>");
            }
        }
        Err(e) => {
            let _ = writeln!(out, "  sc: {e}");
        }
    }
    match std::process::Command::new("tasklist")
        .args(["/fi", "IMAGENAME eq audiodg.exe", "/nh"])
        .output()
    {
        Ok(o) => {
            let text = String::from_utf8_lossy(&o.stdout);
            let found = text
                .lines()
                .find(|l| l.to_ascii_lowercase().contains("audiodg"));
            let _ = writeln!(
                out,
                "  audiodg: {}",
                found
                    .map(|l| l.trim())
                    .unwrap_or("не запущен (он работает только пока играет звук)")
            );
        }
        Err(e) => {
            let _ = writeln!(out, "  tasklist: {e}");
        }
    }
    match audiodg_pid() {
        Some(pid) => match protection_level(pid) {
            Some(level) => {
                // PROCESS_PROTECTION_LEVEL: NONE=0xFFFFFFFE, SAME=0xFFFFFFFF,
                // остальные значения — реальная PPL-защита.
                let verdict = match level {
                    0xFFFF_FFFE => " (не защищён — APO загрузится)",
                    0xFFFF_FFFF => " (уровень SAME — защита не активна)",
                    _ => " (ЗАЩИЩЁН PPL — неподписанная DLL не загрузится)",
                };
                let _ = writeln!(
                    out,
                    "  audiodg pid={pid}, protection level=0x{level:X}{verdict}"
                );
            }
            None => {
                let _ = writeln!(
                    out,
                    "  audiodg pid={pid}, protection level: <нет доступа> — отказ чтения\n  \
                     обычно означает, что защита PPL активна"
                );
            }
        },
        None => {
            let _ = writeln!(
                out,
                "  audiodg: не запущен — защиты не проверить; включите любой звук и запустите diag снова"
            );
        }
    }

    crash_events(&mut out);

    for (name, cap) in [("apo.log", 2000usize), ("trace.txt", 1500usize)] {
        if let Ok(t) = std::fs::read(program_data().join(name)) {
            let text = String::from_utf8_lossy(&t);
            let tail: String = text
                .chars()
                .rev()
                .take(cap)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            let _ = writeln!(out, "\n{name} (хвост):\n{tail}");
        }
    }

    print!("{out}");

    let file = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("wibeeq_diag.txt")))
        .unwrap_or_else(|| PathBuf::from("wibeeq_diag.txt"));
    match std::fs::write(&file, &out) {
        Ok(()) => println!("\nОтчёт сохранён: {}", file.display()),
        Err(e) => eprintln!("\nне удалось сохранить отчёт: {e}"),
    }
}

fn confirm(prompt: &str, assume_yes: bool) -> bool {
    if assume_yes {
        return true;
    }
    print!("{prompt} [y/N] ");
    io::stdout().flush().ok();
    let mut line = String::new();
    if io::stdin().read_line(&mut line).is_err() {
        return false;
    }
    matches!(
        line.trim().to_ascii_lowercase().as_str(),
        "y" | "yes" | "д" | "да"
    )
}

fn restart_audio() {
    println!("Перезапускаю службу AudioSrv (звук прервётся на пару секунд)...");
    let status = std::process::Command::new("powershell")
        .args(["-NoProfile", "-Command", "Restart-Service audiosrv -Force"])
        .status();
    match status {
        Ok(s) if s.success() => println!("AudioSrv перезапущена."),
        _ => println!(
            "Не удалось перезапустить AudioSrv автоматически.\n\
             Выполните от имени администратора: Restart-Service audiosrv (или перезагрузите ПК)."
        ),
    }
}

fn fail(msg: &str) -> ! {
    eprintln!("ОШИБКА: {msg}");
    eprintln!(
        "Если изменения внесены частично — запустите `wibeeq-install uninstall` \
         (журнал: {}), либо восстановите вручную.",
        journal_path().display()
    );
    std::process::exit(1);
}

/// Эндпоинт по умолчанию (eRender/eMultimedia) через IMMDeviceEnumerator.
fn default_render_endpoint() -> Option<String> {
    use windows::Win32::Media::Audio::{eMultimedia, eRender, MMDeviceEnumerator, IMMDeviceEnumerator};
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator = match CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) {
            Ok(e) => e,
            Err(e) => {
                eprintln!("IMMDeviceEnumerator недоступен: {e}");
                return None;
            }
        };
        let device = match enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("GetDefaultAudioEndpoint: {e}");
                return None;
            }
        };
        let id = device.GetId().ok()?;
        let s = id.to_string().ok();
        CoTaskMemFree(Some(id.0 as *const std::ffi::c_void));
        // id вида \?\SWD#MMDEVAPI#{0.0.0.00000000}.{<endpoint guid>}
        let tail = s?.rsplit('.').next()?.to_owned();
        normalize_guid(&tail)
    }
}

/// Даёт группе Users (SID S-1-5-32-545) и LOCAL SERVICE (SID S-1-5-19, под ним
/// работает audiodg) право изменения каталога конфига: UI без админ-прав пишет
/// config.json, а APO внутри audiodg читает его и пишет маркер apo_loaded.txt.
fn grant_users_modify(dir: &std::path::Path) {
    let ok = std::process::Command::new("icacls")
        .arg(dir.as_os_str())
        .args([
            "/grant",
            "*S-1-5-32-545:(OI)(CI)M",
            "*S-1-5-19:(OI)(CI)M",
            "/q",
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        eprintln!(
            "предупреждение: не удалось выдать права на {} — \
             UI не сможет менять системный конфиг без админ-прав, \
             а audiodg не сможет читать конфиг и писать маркер",
            dir.display()
        );
    }
}

fn install(endpoint_arg: &str, dll_arg: Option<&str>, dry_run: bool, yes: bool, restart: bool) {
    let endpoint = if endpoint_arg.eq_ignore_ascii_case("default") {
        match default_render_endpoint() {
            Some(g) => g,
            None => {
                eprintln!("Не удалось определить эндпоинт по умолчанию. Выберите вручную: wibeeq-install list");
                std::process::exit(2);
            }
        }
    } else {
        match normalize_guid(endpoint_arg) {
            Some(g) => g,
            None => {
                eprintln!("Неверный GUID эндпоинта: {endpoint_arg}");
                std::process::exit(2);
            }
        }
    };
    if load_journal().is_some() {
        eprintln!(
            "Установка уже выполнена (журнал {}). Сначала запустите uninstall.",
            journal_path().display()
        );
        std::process::exit(2);
    }
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let ep_path = format!(
        "{RENDER_KEY}\\{}",
        endpoint.as_str()
    );
    if hklm.open_subkey_with_flags(&ep_path, KEY_READ).is_err() {
        eprintln!("Эндпоинт {endpoint} не найден в реестре. Список: wibeeq-install list");
        std::process::exit(2);
    }
    let Some(src_dll) = find_dll(dll_arg) else {
        eprintln!(
            "wibeeq_apo.dll не найден (положите рядом с установщиком или укажите --dll PATH)"
        );
        std::process::exit(2);
    };

    let app_dir = program_files_app_dir();
    let dst_dll = app_dir.join(DLL_NAME);
    println!("План установки:");
    println!("  эндпоинт : {endpoint}");
    println!(
        "  DLL      : {} -> {}",
        src_dll.display(),
        dst_dll.display()
    );
    println!("  реестр   : HKLM\\SOFTWARE\\Classes\\CLSID\\{CLSID_STR}");
    println!("             HKLM\\SOFTWARE\\Classes\\AudioEngine\\AudioProcessingObjects\\{CLSID_STR}");
    println!("             HKLM\\{ep_path}\\FxProperties -> {SFX_PKEY_NAME} = {CLSID_STR}");
    println!("  журнал   : {}", journal_path().display());
    if dry_run {
        println!("(--dry-run: изменений не вносим)");
        return;
    }
    if !confirm("Установить WibeEQ APO на этот эндпоинт?", yes) {
        println!("Отменено.");
        return;
    }

    let mut journal = Journal {
        endpoint: endpoint.clone(),
        dll_path: dst_dll.to_string_lossy().into_owned(),
        ..Default::default()
    };
    journal.installed_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    // 1. DLL
    if !app_dir.exists() {
        if let Err(e) = std::fs::create_dir_all(&app_dir) {
            fail(&format!(
                "не удалось создать {}: {e} (нужны права администратора)",
                app_dir.display()
            ));
        }
        journal.created_dirs.push(app_dir.to_string_lossy().into_owned());
    }
    if let Err(e) = std::fs::copy(&src_dll, &dst_dll) {
        fail(&format!("не удалось скопировать DLL: {e}"));
    }

    // 2. COM-регистрация
    let clsid_path = format!(r"SOFTWARE\Classes\CLSID\{CLSID_STR}");
    let inproc_path = format!("{clsid_path}\\InprocServer32");
    let (clsid_key, disp) = match hklm.create_subkey(&clsid_path) {
        Ok(v) => v,
        Err(e) => fail(&format!(
            "не удалось создать ключ CLSID: {e} (нужны права администратора)"
        )),
    };
    journal.com_key_created = disp == REG_CREATED_NEW_KEY;
    if let Err(e) = clsid_key.set_value("", &"WibeEQ SFX APO") {
        fail(&format!("CLSID: {e}"));
    }
    let (inproc, _) = match hklm.create_subkey(&inproc_path) {
        Ok(v) => v,
        Err(e) => fail(&format!("не удалось создать InprocServer32: {e}")),
    };
    if !journal.com_key_created {
        journal.com_old_server = inproc.get_value::<String, _>("").ok();
    }
    if let Err(e) = inproc.set_value("", &dst_dll.to_string_lossy().into_owned()) {
        fail(&format!("InprocServer32: {e}"));
    }
    if let Err(e) = inproc.set_value("ThreadingModel", &"Both") {
        fail(&format!("ThreadingModel: {e}"));
    }

    // 2b. Регистрация APO для аудио-движка. Без ключа
    // AudioEngine\AudioProcessingObjects\{CLSID} audiodg не загружает эффект,
    // даже если SFX CLSID прописан в FxProperties эндпоинта (проверено:
    // вендорные APO все имеют этот ключ). Значения зеркалят APO_REG_PROPERTIES.
    let engine_path =
        format!(r"SOFTWARE\Classes\AudioEngine\AudioProcessingObjects\{CLSID_STR}");
    match hklm.create_subkey(&engine_path) {
        Ok((ek, disp)) => {
            journal.apo_engine_key_created = disp == REG_CREATED_NEW_KEY;
            const IID_IAUDIO_PROCESSING_OBJECT: &str =
                "{FD7F2B29-24D0-4B5C-B177-592C39F9CA10}";
            // Flags=9 (INPLACE|BITSPERSAMPLE) — как у Waves MaxxAudio; это значение
            // проверено живой загрузкой в audiodg на Win10.
            let r = ek
                .set_value("FriendlyName", &"WibeEQ SFX")
                .and(ek.set_value("Copyright", &"WibeEQ project"))
                .and(ek.set_value("MajorVersion", &1u32))
                .and(ek.set_value("MinorVersion", &0u32))
                .and(ek.set_value("Flags", &9u32))
                .and(ek.set_value("MinInputConnections", &1u32))
                .and(ek.set_value("MaxInputConnections", &1u32))
                .and(ek.set_value("MinOutputConnections", &1u32))
                .and(ek.set_value("MaxOutputConnections", &1u32))
                .and(ek.set_value("MaxInstances", &u32::MAX))
                .and(ek.set_value("NumAPOInterfaces", &1u32))
                .and(ek.set_value("APOInterface0", &IID_IAUDIO_PROCESSING_OBJECT));
            if let Err(e) = r {
                fail(&format!("AudioEngine\\AudioProcessingObjects: {e}"));
            }
        }
        Err(e) => fail(&format!(
            "не удалось создать ключ AudioEngine\\AudioProcessingObjects (нужны права администратора): {e}"
        )),
    }

    // 3. FxProperties эндпоинта.
    // Ключ принадлежит TrustedInstaller/SYSTEM и у админов есть только SetValue+ReadKey,
    // поэтому открываем с минимальными правами (KEY_READ|KEY_SET_VALUE), а не KEY_WRITE
    // (create_subkey/KEY_WRITE запрашивают CreateSubKey → отказ доступа даже от админа).
    let fx_path = format!("{ep_path}\\FxProperties");
    let (fx_key, key_created) =
        match hklm.open_subkey_with_flags(&fx_path, KEY_READ | KEY_SET_VALUE) {
            Ok(k) => (k, false),
            Err(_) => match hklm.create_subkey(&fx_path) {
                Ok((k, disp)) => (k, disp == REG_CREATED_NEW_KEY),
                Err(e) => fail(&format!(
                    "не удалось открыть/создать FxProperties (нужны права администратора): {e}"
                )),
            },
        };
    // Значение движок принимает только как REG_MULTI_SZ (список CLSID): одиночный
    // REG_SZ с тем же CLSID audiodg молча игнорирует. Складываем наш CLSID к уже
    // существующим (например, Waves), чтобы не ломать цепочку вендора.
    let old = read_fx_value(&fx_key);
    let mut list: Vec<String> = match &old {
        Some(v) => v
            .entries()
            .into_iter()
            .filter(|s| !s.eq_ignore_ascii_case(CLSID_STR))
            .collect(),
        None => Vec::new(),
    };
    let journal_old = if list.is_empty() {
        None
    } else {
        match &old {
            Some(FxValue::One(s)) if !s.eq_ignore_ascii_case(CLSID_STR) && list.len() == 1 => {
                Some(FxValue::One(list[0].clone()))
            }
            _ => Some(FxValue::Many(list.clone())),
        }
    };
    list.push(CLSID_STR.to_string());
    if let Err(e) = fx_key.set_value(SFX_PKEY_NAME, &list) {
        fail(&format!("не удалось записать SFX CLSID в FxProperties: {e}"));
    }
    journal.fx = Some(FxBackup {
        key_path: fx_path,
        key_created,
        old_value: journal_old,
    });

    // 3b. audiodg — защищённый процесс (PPL) и не грузит неподписанную DLL.
    // Отключаем защиту аудио-процесса; вступает в силу только после ПЕРЕЗАГРУЗКИ Windows.
    let audio_key = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Audio";
    match hklm.create_subkey(audio_key) {
        Ok((ak, _)) => {
            journal.protected_dg_old = ak.get_value::<u32, _>("DisableProtectedAudioDG").ok();
            if let Err(e) = ak.set_value("DisableProtectedAudioDG", &1u32) {
                eprintln!("предупреждение: не удалось установить DisableProtectedAudioDG=1: {e}");
            }
        }
        Err(e) => eprintln!("предупреждение: ключ Audio недоступен: {e}"),
    }

    // 4. Конфиг по умолчанию (unity — безопасно) + права на каталог конфига:
    // Users (UI без админ-прав) и LOCAL SERVICE (audiodg читает конфиг и пишет маркер).
    // Права выдаём всегда, даже если конфиг уже есть (переустановка/старая версия).
    match wibeeq_common::ensure_config_dir() {
        Ok(()) => {
            if let Some(parent) = wibeeq_common::config_path().parent() {
                grant_users_modify(parent);
            }
            if !wibeeq_common::config_path().exists() {
                match wibeeq_common::save_preset(&wibeeq_dsp::Preset::default()) {
                    Ok(()) => journal.config_created = true,
                    Err(e) => eprintln!("предупреждение: не удалось записать конфиг: {e}"),
                }
            }
        }
        Err(e) => eprintln!("предупреждение: не удалось создать каталог конфига: {e}"),
    }

    if let Err(e) = save_journal(&journal) {
        fail(&format!(
            "установка выполнена, но журнал не сохранён ({e}) — запомните изменения вручную!"
        ));
    }

    println!(
        "Установка завершена.\n\
         ВАЖНО: для загрузки APO нужна ПЕРЕЗАГРУЗКА Windows — только после неё audiodg\n\
         запускается без защиты (PPL) и подхватывает неподписанный wibeeq_apo.dll.\n\
         Проверка после перезагрузки: проиграть звук, затем должен появиться файл\n\
         C:\\ProgramData\\WibeEQ\\apo_loaded.txt (маркер загрузки APO)."
    );
    if restart {
        restart_audio();
    } else {
        println!(
            "Для применения перезапустите аудио-службу от имени администратора:\n  \
             Restart-Service audiosrv\n(или перезагрузите компьютер). \
             Полный откат: wibeeq-install uninstall"
        );
    }
}

fn uninstall(dry_run: bool, yes: bool, restart: bool) {
    let Some(journal) = load_journal() else {
        eprintln!(
            "Журнал установки не найден ({}). Откатывать нечего.",
            journal_path().display()
        );
        std::process::exit(2);
    };
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    println!("План отката:");
    println!("  эндпоинт : {}", journal.endpoint);
    if let Some(fx) = &journal.fx {
        println!(
            "  FxProperties: {}",
            match &fx.old_value {
                Some(v) => format!("восстановить {}", v.entries().join(";")),
                None => "удалить значение SFX".into(),
            }
        );
    }
    println!("  COM-ключ : HKLM\\SOFTWARE\\Classes\\CLSID\\{CLSID_STR} — удалить");
    println!("  DLL      : {} — удалить", journal.dll_path);
    if dry_run {
        println!("(--dry-run: изменений не вносим)");
        return;
    }
    if !confirm("Выполнить полный откат WibeEQ APO?", yes) {
        println!("Отменено.");
        return;
    }

    let mut errors = Vec::new();

    // 1. FxProperties — открываем с минимальными правами (см. install).
    if let Some(fx) = &journal.fx {
        match hklm.open_subkey_with_flags(&fx.key_path, KEY_READ | KEY_SET_VALUE) {
            Ok(key) => {
                let r = match &fx.old_value {
                    Some(FxValue::One(v)) => key.set_value(SFX_PKEY_NAME, v),
                    Some(FxValue::Many(v)) => key.set_value(SFX_PKEY_NAME, v),
                    None => key.delete_value(SFX_PKEY_NAME),
                };
                if let Err(e) = r {
                    errors.push(format!("FxProperties: {e}"));
                }
                if fx.key_created
                    && let Some((parent, name)) = fx.key_path.rsplit_once('\\')
                    && let Ok(pk) = hklm.open_subkey_with_flags(parent, KEY_WRITE)
                {
                    let _ = pk.delete_subkey_all(name);
                }
            }
            Err(e) => errors.push(format!("FxProperties недоступен: {e}")),
        }
    }

    // 2. COM-ключ
    let classes = hklm.open_subkey_with_flags(r"SOFTWARE\Classes\CLSID", KEY_WRITE);
    match classes {
        Ok(classes) => {
            if journal.com_key_created {
                if let Err(e) = classes.delete_subkey_all(CLSID_STR) {
                    errors.push(format!("удаление CLSID: {e}"));
                }
            } else if let Some(old) = &journal.com_old_server
                && let Ok(inproc) =
                    classes.open_subkey_with_flags(format!("{CLSID_STR}\\InprocServer32"), KEY_WRITE)
            {
                let _ = inproc.set_value("", old);
            }
        }
        Err(e) => errors.push(format!(
            "нет доступа к SOFTWARE\\Classes\\CLSID: {e}"
        )),
    }

    // 2b. Ключ AudioEngine\AudioProcessingObjects
    if journal.apo_engine_key_created
        && let Ok(eng) = hklm.open_subkey_with_flags(
            r"SOFTWARE\Classes\AudioEngine\AudioProcessingObjects",
            KEY_WRITE,
        )
        && let Err(e) = eng.delete_subkey_all(CLSID_STR)
    {
        errors.push(format!("удаление AudioProcessingObjects: {e}"));
    }

    // 3. DLL и каталоги
    if let Err(e) = std::fs::remove_file(&journal.dll_path)
        && e.kind() != io::ErrorKind::NotFound
    {
        errors.push(format!("удаление DLL: {e}"));
    }
    for dir in journal.created_dirs.iter().rev() {
        let _ = std::fs::remove_dir(dir);
    }

    // 4. Конфиг, созданный нами
    if journal.config_created {
        let _ = std::fs::remove_file(wibeeq_common::config_path());
    }

    // 4b. Восстановить защиту audiodg (DisableProtectedAudioDG)
    match hklm.open_subkey_with_flags(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Audio", KEY_WRITE)
    {
        Ok(ak) => match journal.protected_dg_old {
            Some(v) => {
                let _ = ak.set_value("DisableProtectedAudioDG", &v);
            }
            None => {
                let _ = ak.delete_value("DisableProtectedAudioDG");
            }
        },
        Err(e) => errors.push(format!("ключ Audio: {e}")),
    }

    // 5. Журнал
    let _ = std::fs::remove_file(journal_path());
    let _ = std::fs::remove_dir(program_data());

    if errors.is_empty() {
        println!("Откат завершён.");
    } else {
        eprintln!("Откат завершён с ошибками (нужны права администратора?):");
        for e in &errors {
            eprintln!("  - {e}");
        }
    }
    if restart {
        restart_audio();
    } else {
        println!(
            "Для применения перезапустите аудио-службу: Restart-Service audiosrv (администратор)."
        );
    }
}

fn status() {
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let registered = hklm
        .open_subkey_with_flags(format!(r"SOFTWARE\Classes\CLSID\{CLSID_STR}\InprocServer32"), KEY_READ)
        .and_then(|k| k.get_value::<String, _>(""))
        .ok();
    println!(
        "COM-регистрация: {}",
        match &registered {
            Some(p) => format!("есть, DLL = {p}"),
            None => "нет".into(),
        }
    );
    match load_journal() {
        Some(j) => {
            println!(
                "Журнал: эндпоинт {} (unix {}), DLL {}",
                j.endpoint, j.installed_unix, j.dll_path
            );
            if let Some(fx) = &j.fx {
                println!(
                    "  Fx: {} (создан нами: {}, старое значение: {:?})",
                    fx.key_path, fx.key_created, fx.old_value
                );
            }
        }
        None => println!("Журнал установки: отсутствует"),
    }
    println!("Конфиг: {}", wibeeq_common::config_path().display());
    if let Ok(eps) = list_endpoints() {
        for e in eps.iter().filter(|e| {
            e.sfx
                .as_deref()
                .is_some_and(|s| s.split(';').any(|p| p.eq_ignore_ascii_case(CLSID_STR)))
        }) {
            println!("Эндпоинт с WibeEQ SFX: {} ({})", e.name, e.guid);
        }
    }
}

fn usage() {
    println!(
        "WibeEQ installer\n\n\
         Использование:\n  \
         wibeeq-install list\n  \
         wibeeq-install status\n  \
         wibeeq-install diag [--trace]\n  \
         wibeeq-install install --endpoint <GUID> [--dll <path>] [--dry-run] [--yes] [--restart-audio]\n  \
         wibeeq-install uninstall [--dry-run] [--yes] [--restart-audio]\n\n\
         Права: list/status/diag работают без администратора;\n\
         install/uninstall сами запрашивают повышение прав (UAC) — от него можно отказаться.\n\
         diag сохраняет отчёт wibeeq_diag.txt рядом с exe;\n\
         diag --trace дополнительно включает подробную трассировку APO (trace.txt)."
    );
}

fn interactive_menu() {
    use std::io::Write;
    loop {
        println!();
        println!("=== WibeEQ — системный эквалайзер ===");
        println!(
            "Состояние: {}",
            if load_journal().is_some() {
                "УСТАНОВЛЕН"
            } else {
                "не установлен"
            }
        );
        println!("  [1] Установить на устройство по умолчанию");
        println!("  [2] Удалить (полный откат)");
        println!("  [3] Статус и список устройств");
        println!("  [4] Диагностика (wibeeq_diag.txt)");
        println!("  [0] Выход");
        print!("Выбор: ");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line).is_err() {
            break;
        }
        match line.trim().to_ascii_lowercase().as_str() {
            "1" => {
                if !is_admin() {
                    let elevated = try_elevate(&[
                        "install".into(),
                        "--endpoint".into(),
                        "default".into(),
                        "--yes".into(),
                        "--restart-audio".into(),
                        "--reboot-prompt".into(),
                    ]);
                    if elevated {
                        println!("UAC: подтвердите запрос — установка продолжится в новом окне.");
                        break;
                    }
                    continue;
                }
                install("default", None, false, true, true);
                prompt_reboot();
            }
            "2" => {
                if !is_admin() {
                    let elevated = try_elevate(&[
                        "uninstall".into(),
                        "--yes".into(),
                        "--restart-audio".into(),
                        "--reboot-prompt".into(),
                    ]);
                    if elevated {
                        println!("UAC: подтвердите запрос — удаление продолжится в новом окне.");
                        break;
                    }
                    continue;
                }
                uninstall(false, true, true);
                prompt_reboot();
            }
            "3" => {
                status();
                println!();
                println!("Render-эндпоинты:");
                print_endpoints();
            }
            "4" => diag(false),
            "0" | "" => break,
            _ => println!("Непонятный выбор, введите 0-4"),
        }
    }
}

fn prompt_reboot() {
    println!();
    println!("Для активации системного EQ нужна ПЕРЕЗАГРУЗКА Windows.");
    if !confirm("Перезагрузить компьютер сейчас (через 15 секунд)?", false) {
        println!("Перезагрузите вручную позже — до этого эквалайзер системно не активируется.");
        return;
    }
    let st = std::process::Command::new("shutdown")
        .args(["/r", "/t", "15", "/c", "WibeEQ: reboot to activate system EQ"])
        .status();
    match st {
        Ok(s) if s.success() => {
            println!("Перезагрузка через 15 секунд. Отменить: shutdown /a");
        }
        _ => eprintln!("не удалось запланировать перезагрузку — выполните её вручную"),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        interactive_menu();
        return;
    }
    let cmd = args.first().map(String::as_str).unwrap_or("help");
    let flag = |name: &str| args.iter().any(|a| a == name);
    let opt = |name: &str| -> Option<String> {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };

    match cmd {
        "list" => {
            println!("Render-эндпоинты:");
            print_endpoints();
        }
        "status" => status(),
        "diag" => diag(flag("--trace")),
        "install" => {
            let Some(ep) = opt("--endpoint") else {
                eprintln!("Нужен --endpoint <GUID> (см. `wibeeq-install list`)");
                std::process::exit(2);
            };
            let dry = flag("--dry-run");
            if !dry && !is_admin() {
                if try_elevate(&args) {
                    println!("UAC: подтвердите запрос — установка продолжится в новом окне.");
                }
                return;
            }
            install(
                &ep,
                opt("--dll").as_deref(),
                dry,
                flag("--yes"),
                flag("--restart-audio"),
            );
            if !dry && flag("--reboot-prompt") {
                prompt_reboot();
                pause();
            }
        }
        "uninstall" => {
            let dry = flag("--dry-run");
            if !dry && !is_admin() {
                if try_elevate(&args) {
                    println!("UAC: подтвердите запрос — удаление продолжится в новом окне.");
                }
                return;
            }
            uninstall(dry, flag("--yes"), flag("--restart-audio"));
            if !dry && flag("--reboot-prompt") {
                prompt_reboot();
                pause();
            }
        }
        _ => {
            usage();
            println!();
            print_endpoints();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_guid_forms() {
        let g = normalize_guid("{8b5a7c3d-2f6e-4a91-b0d4-6e2f8a5c1d77}").unwrap();
        assert_eq!(g, "{8B5A7C3D-2F6E-4A91-B0D4-6E2F8A5C1D77}");
        assert_eq!(normalize_guid("8b5a7c3d2f6e4a91b0d46e2f8a5c1d77").unwrap(), g);
        assert!(normalize_guid("not-a-guid").is_none());
        assert!(normalize_guid("{8B5A7C3D}").is_none());
    }

    #[test]
    fn journal_roundtrip() {
        let j = Journal {
            endpoint: "{X}".into(),
            dll_path: r"C:\Program Files\WibeEQ\wibeeq_apo.dll".into(),
            created_dirs: vec![r"C:\Program Files\WibeEQ".into()],
            com_key_created: true,
            com_old_server: None,
            fx: Some(FxBackup {
                key_path: "A\\B".into(),
                key_created: false,
                old_value: Some(FxValue::One("{old-clsid}".into())),
            }),
            config_created: true,
            protected_dg_old: None,
            apo_engine_key_created: false,
            installed_unix: 123456,
        };
        let s = serde_json::to_string(&j).unwrap();
        assert_eq!(serde_json::from_str::<Journal>(&s).unwrap(), j);
    }

    #[test]
    fn clsid_matches_apo_crate() {
        let g = wibeeq_apo::CLSID_WIBEEQ_SFX;
        let from_apo = format!(
            "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
            g.data1, g.data2, g.data3,
            g.data4[0], g.data4[1], g.data4[2], g.data4[3],
            g.data4[4], g.data4[5], g.data4[6], g.data4[7]
        );
        assert_eq!(
            from_apo.to_ascii_uppercase(),
            CLSID_STR.to_ascii_uppercase(),
            "CLSID_STR в common должен совпадать с CLSID в apo"
        );
    }
}
