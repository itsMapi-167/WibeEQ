# WibeEQ — системный эквалайзер для Windows (APO)

WibeEQ — параметрический эквалайзер уровня GraphWorks EQ, работающий как **системный SFX APO**
(Audio Processing Object). Он встраивается в аудио-конвейер Windows и обрабатывает звук выбранного
устройства воспроизведения до его вывода, **без изменения битового потока источника** (обработка
в float32 внутри WASAPI). Качество не деградирует: при `bypass` или unity-настройках сигнал
проходит без изменений.

- Ядро DSP (биквады Peak/LowShelf/HighShelf, конволюция IR, генератор тона) — crate `wibeeq-dsp`.
- APO-модуль (COM DLL, загружается в `audiodg.exe`) — crate `wibeeq-apo`.
- GUI на egui (редактор «точек»/графика, пресеты, импорт/экспорт) — crate `wibeeq-ui`.
- Установщик/деинсталлятор с журналом отката — crate `wibeeq-install`.
- Общий конфиг и горячая перезагрузка — crate `wibeeq-common`.

Конфигурация живёт в `C:\ProgramData\WibeEQ\config.json` и подхватывается APO «на лету»
(событие `Local\WibeEQ_ConfigReload`, опрос ≤ 500 мс) — перезапуск аудио не требуется.

---

## ⚠ 0. Текущий статус и ограничение Windows (PPL) — ПРОЧТИТЕ ПЕРВЫМ

Код и установка корректны: DLL в `Program Files`, COM-CLSID зарегистрирован, SFX-значение
прописано на активное устройство по умолчанию, `audiosrv` перезапущена, **звук работает, система
стабильна**.

**Однако фактической обработки звука сейчас НЕТ.** Причина — защита Windows:

- `audiodg.exe` (аудио-движок, куда грузятся SFX APO) работает как **защищённый процесс
  (Protected Process Light)**. Он загружает только DLL, подписанные доверенным для Windows
  подписчиком (WHQL/attestation). Наша **неподписанная** `wibeeq_apo.dll` в него не загружается,
  и Windows **молча пропускает** SFX-эффект — звук идёт в обход эквалайзера.

Как это проверено (не зависит от защиты процесса): APO при загрузке пишет маркер
`C:\ProgramData\WibeEQ\apo_loaded.txt` из `Initialize`. После перезапуска аудио и воспроизведения
маркер **не появляется** → `audiodg` не вызывает наш APO. При этом та же DLL в обычном процессе
грузится и обрабатывает сигнал (тест `com_harness` подтверждает усиление +12 дБ).

> `tasklist /m` и `Process.Modules` для `audiodg` недоступны из-за PPL, поэтому маркер-файл —
> единственный надёжный внешний способ убедиться, что APO действительно загружен.

**Чтобы эквалайзер реально заработал системно, нужен один из вариантов (это компромисс по
безопасности — решение принимает пользователь):**

> **ТЕКУЩИЙ СТАТУС (01.12.2026): выбран вариант A.** `DisableProtectedAudioDG = 1` установлен
> (теперь это делает сам установщик и откатывает при `uninstall`). **Требуется ПЕРЕЗАГРУЗКА
> Windows** — только после неё `audiodg` запускается без защиты и подхватывает APO. До перезагрузки
> эквалайзер системно не применяется (звук идёт в обход, система стабильна). После перезагрузки
> проигруйте звук и проверьте появление `C:\ProgramData\WibeEQ\apo_loaded.txt` — это подтверждает
> загрузку APO.

| Вариант | Действие | Перезагрузка | Влияние на безопасность |
|---|---|---|---|
| **A** | `DisableProtectedAudioDG=1` в реестре + перезапуск `audiosrv` | не нужна | снижает защиту аудио-процесса (обратимо) |
| **B** | тестовый режим `bcdedit /set testsigning on` + подписать DLL тест-сертификатом | нужна | ослабляет политику подписи, водяной знак на рабочем столе |
| **C** | полноценная подпись attestation/WHQL | не нужна | безопасно, но требует EV-сертификат + Microsoft (платно/долго) |

Вариант **A** (от администратора, обратимо):

```powershell
reg add "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Audio" /v DisableProtectedAudioDG /t REG_DWORD /d 1 /f
Restart-Service audiosrv -Force
# проверка: после воспроизведения звука должен появиться файл
#   C:\ProgramData\WibeEQ\apo_loaded.txt   (маркер загрузки APO)
```

Откат варианта A:

```powershell
reg delete "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Audio" /v DisableProtectedAudioDG /f
Restart-Service audiosrv -Force
```

Если системная интеграция не включена (ни один вариант не применён), GUI-редактор всё равно можно
использовать для **прослушивания внутри приложения** (локальный cpal-поток) — но на звук других
программ он влиять не будет.

---


- Windows 10/11 x64.
- Rust (stable), Git.
- Права администратора для установки (запись в HKLM и `C:\Program Files`).
- Сборка ведётся из `D:\Qoder\WibeCode\wibeeq`.

---

## 2. Сборка

```bash
cd D:\Qoder\WibeCode\wibeeq
cargo build --release -p wibeeq-apo -p wibeeq-install -p wibeeq-ui
```

Для автозапроса UAC при двойном клике в `wibeeq-install.exe` вшивается манифест
`requireAdministrator` (rustc по умолчанию вшивает `asInvoker`, поэтому заменяем пост-фактум
через `mt.exe` из Windows SDK):

```bat
"C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64\mt.exe" -nologo ^
  -manifest install\installer.manifest -outputresource:target\release\wibeeq-install.exe;#1
```

Артефакты:
- `target\release\wibeeq_apo.dll` — APO-модуль.
- `target\release\wibeeq-install.exe` — установщик.
- `target\release\wibeeq-ui.exe` — графический редактор.

Тесты и линтер:

```bash
cargo test --workspace
cargo clippy --workspace --all-targets
```

---

## 3. Установка

### Способ 1 — в один клик (рекомендуется)

1. Скачайте `WibeEQ-v0.1.1-windows-x64.zip` из релиза и распакуйте в любую папку
   (`wibeeq-install.exe` и `wibeeq_apo.dll` должны лежать рядом).
2. **Двойной клик по `wibeeq-install.exe`** — Windows сама запросит права администратора (UAC),
   в exe встроен манифест `requireAdministrator`.
3. В меню выберите **[1] Установить на устройство по умолчанию**.
4. На вопрос о перезагрузке ответьте «да» (перезагрузка активирует системный EQ) — будет
   запланирована через 15 секунд, отмена: `shutdown /a`.

Всё: копирование DLL, COM-регистрация, SFX-значение, `DisableProtectedAudioDG=1`, конфиг,
журнал отката и перезапуск аудио выполняются автоматически.

### Способ 2 — из командной строки

Установщик сам находит устройство воспроизведения **по умолчанию** через COM
(`IMMDeviceEnumerator`), копирует DLL в `C:\Program Files\WibeEQ\`, регистрирует COM-CLSID
`{8B5A7C3D-2F6E-4A91-B0D4-6E2F8A5C1D77}`, прописывает его как SFX-эффект эндпоинта
(значение `{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},5` в `...\MMDevices\Audio\Render\{GUID}\FxProperties`),
ставит `DisableProtectedAudioDG=1` и пишет все изменения в журнал отката
`C:\ProgramData\WibeEQ\uninstall.json`.

Запустите **от имени администратора**:

```powershell
D:\Qoder\WibeCode\wibeeq\target\release\wibeeq-install.exe install --endpoint default --yes --restart-audio
```

Флаги:
- `--endpoint default` — устройство по умолчанию (или укажите GUID: `--endpoint "{84F46FF3-...}"`).
- `--yes` — без интерактивного подтверждения.
- `--restart-audio` — сразу перезапустить службу `audiosrv` (звук прервётся на ~1 с).

После установки звук пойдёт через WibeEQ. Изначально конфиг = unity (без полос), т.е. звучание
не отличается от исходного, пока вы не настроите его в GUI.

> **Важно про права.** Ключ `FxProperties` принадлежит TrustedInstaller/SYSTEM, и даже у
> администраторов на него есть только права `SetValue` и `ReadKey` (без `CreateSubKey`). Поэтому
> установщик открывает ключ с **минимальными** правами `KEY_READ | KEY_SET_VALUE` — этого
> достаточно для записи значения. Никакого захвата владения ключом не выполняется: системные
> объекты не модифицируются, откат полностью обратим.

---

## 4. Проверка статуса

```powershell
D:\Qoder\WibeCode\wibeeq\target\release\wibeeq-install.exe status
```

Показывает: наличие COM-регистрации и путь к DLL, эндпоинт из журнала, признак
«эндпоинт с WibeEQ SFX», существование конфига. Дополнительно:

```powershell
Get-Service audiosrv          # должна быть Running
Get-Process audiodg           # должен существовать (загружает наш APO)
```

---

## 5. Использование GUI

Запустите `wibeeq-ui.exe` (обычные права, не админ). В тулбаре:

- **BYPASS** — временно пропустить сигнал без обработки (и в системном APO тоже).
- **Системный EQ (APO)** — включает/выключает применение настроек к системному устройству.
  При включении GUI записывает текущий пресет в `config.json` и шлёт сигнал перезагрузки APO;
  при выключении записывает пресет с `bypass = true`.
- Редактор графика: добавляйте «точки» (полосы Peak / LowShelf / HighShelf), наклоняйте график
  вправо/влево (tilt), регулируйте предусиление (preamp).
- Пресеты: импорт/экспорт JSON, AutoEQ CSV, EqualizerAPO txt; конволюция IR и генератор тона.

Изменения применяются к системному звуку сразу (горячая перезагрузка), перезапуск аудио не нужен.

---

## 6. Конфигурация и горячая перезагрузка

- Файл: `C:\ProgramData\WibeEQ\config.json`.
- Переменная окружения `WIBEEQ_CONFIG` может указать другой путь (для тестов).
- APO мониторит событие `Local\WibeEQ_ConfigReload` и перечитывает конфиг ≤ 500 мс.
- Каталог `C:\ProgramData\WibeEQ` доступен группе Users на запись (устанавливается `icacls`),
  поэтому GUI может обновлять конфиг без прав администратора.

---

## 7. Выбор устройства (эндпоинта)

Список доступных устройств воспроизведения:

```powershell
D:\Qoder\WibeCode\wibeeq\target\release\wibeeq-install.exe list
```

WibeEQ ставится на **одно** устройство за раз. Чтобы сменить устройство: сначала `uninstall`,
затем `install --endpoint "{GUID}"`.

---

## 8. Удаление и откат

Полный автоматический откат (от имени администратора):

```powershell
D:\Qoder\WibeCode\wibeeq\target\release\wibeeq-install.exe uninstall --yes --restart-audio
```

Установщик по журналу:
1. удалит SFX-значение из `FxProperties` (или восстановит прежнее, если оно было);
2. удалит COM-ключ CLSID (или восстановит прежний `InprocServer32`);
3. удалит DLL и каталог `C:\Program Files\WibeEQ`;
4. удалит созданный им конфиг и журнал.

Предпросмотр без изменений: `uninstall --dry-run`.

---

## 9. Экстренное восстановление звука

Если после установки пропал звук (маловероятно — APO при любой панике уходит в постоянный
passthrough через `catch_unwind`):

**Вариант A — штатный откат** (рекомендуется): выполните `uninstall --yes --restart-audio` (см. выше).

**Вариант B — вручную, от администратора** (PowerShell):

```powershell
# удалить SFX-значение с минимальными правами (без захвата владения)
$hk=[Microsoft.Win32.RegistryKey]::OpenBaseKey('LocalMachine','Default')
$fx=$hk.OpenSubKey('SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render\{84F46FF3-3569-413E-A1A0-061CE6F4C056}\FxProperties',$false,'SetValue')
$fx.DeleteValue('{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},5',$false); $fx.Close()
Restart-Service audiosrv -Force
```

Замените GUID `{84F46FF3-...}` на GUID вашего эндпоинта (из `uninstall.json` или `status`).
Безопасный режим для этого не нужен — правка реестра и перезапуск `audiosrv` работают в обычной
сессии.

---

## 10. Безопасность системы

- Системные ключи аудио-эндпоинта не меняют владельца; запись SFX идёт только разрешёнными
  админу правами `SetValue`.
- DLL ставится в защищённый `C:\Program Files\WibeEQ` (запись только админом), что исключает
  подмену модуля обычными процессами.
- **Защита audiodg (PPL).** Чтобы неподписанный APO загрузился в аудио-движок, установщик ставит
  `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Audio\DisableProtectedAudioDG = 1`. Это
  **ослабляет защиту аудио-процесса** (выбранный способ активации). Значение фиксируется в журнале
  и **восстанавливается при `uninstall`** (защита возвращается). Вступает в силу только после
  **перезагрузки Windows**. Если защита нужна — не устанавливайте APO или выполните откат.
- Все шаги журналируются — откат гарантированно возвращает систему в исходное состояние.
- При сбое внутри APO модуль немедленно и необратимо переходит в passthrough, звук не пропадает.

---

## 11. Ключевые идентификаторы

| Объект | Значение |
|---|---|
| CLSID SFX APO | `{8B5A7C3D-2F6E-4A91-B0D4-6E2F8A5C1D77}` |
| PKEY SFX (имя значения) | `{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},5` |
| DLL | `C:\Program Files\WibeEQ\wibeeq_apo.dll` |
| Конфиг | `C:\ProgramData\WibeEQ\config.json` |
| Журнал отката | `C:\ProgramData\WibeEQ\uninstall.json` |
| Событие перезагрузки | `Local\WibeEQ_ConfigReload` |
| Эндпоинт по умолчанию (текущая система) | `{84F46FF3-3569-413E-A1A0-061CE6F4C056}` |
