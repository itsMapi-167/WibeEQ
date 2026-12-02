# WibeEQ

Системный параметрический эквалайзер для Windows — аналог [GraphWorks EQ](https://graph.headphones.com/eq).
Работает как **SFX APO** (Audio Processing Object): встраивается в аудио-конвейер Windows и
обрабатывает звук устройства воспроизведения в float32 внутри WASAPI, **без деградации качества**
(при `bypass`/unity сигнал проходит бит-в-бит). Написан на **Rust**, GUI на **egui**.

## Возможности

- Peak + Low/High Shelf биквады (RBJ), предусиление, «точки»/наклон графика (tilt).
- Конволюция IR (partitioned FFT) и генератор тона.
- Пресеты, импорт/экспорт: JSON, AutoEQ CSV, EqualizerAPO txt.
- GUI-редактор графика: клик/drag точек, панель полос, тёмная тема, превью WAV/тон.
- Системный режим (APO) с горячей перезагрузкой конфига и журналом полного отката.

## Структура (Cargo workspace)

| Крейт | Назначение |
|---|---|
| `wibeeq-dsp` | DSP-ядро: биквады, EqChain, конволюция, тон, WAV |
| `wibeeq-common` | конфиг `%ProgramData%\WibeEQ`, seqlock-слот параметров, событие перезагрузки, константы |
| `wibeeq-apo` | COM DLL (SFX APO) на `windows-rs`, загружается в `audiodg.exe` |
| `wibeeq-ui` | графический редактор (egui + cpal) |
| `wibeeq-install` | CLI установщик/деинсталлятор с журналом отката |

## Сборка

```bash
cargo build --release -p wibeeq-apo -p wibeeq-install -p wibeeq-ui
cargo test --workspace
cargo clippy --workspace --all-targets
```

## Установка и использование

Подробно — в [INSTRUCTIONS.md](INSTRUCTIONS.md): установка на устройство по умолчанию, статус,
GUI (тумблер «Системный EQ (APO)»), горячая перезагрузка, выбор эндпоинта, полный откат,
экстренное восстановление звука.

## Текущий статус

Работает на системном звуке: после установки и **перезагрузки Windows** (снимается защита
`audiodg` через `DisableProtectedAudioDG=1`) APO загружается в аудио-движок и обрабатывает
звук всех программ; правки в GUI применяются «на лету» (≤ 0.5 с). Проверено на Windows 10
(подтверждено вызовами `APOProcess` на системном потоке и замерами уровня). Все детали и меры
безопасности — в [INSTRUCTIONS.md](INSTRUCTIONS.md).
