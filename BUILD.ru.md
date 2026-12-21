# Сборка ASIO Link Pro X

[English](BUILD.md) · [К проекту](README.ru.md) · [GitHub Actions](.github/workflows/release.yml)

Все команды выполняются в PowerShell 7.2 или новее из корня репозитория на Windows x64. Для компиляции и тестов не требуется устанавливать или регистрировать аудиодрайверы.

## Инструменты

- Visual Studio 2022 Build Tools с компонентами Desktop development with C++, MSVC x64, Windows SDK и файлами распространяемой среды выполнения VC++ x64.
- Rust через rustup, компилятор MSVC x64 и rustfmt.
- Для тестов и упаковки нужны Python x64 с pip (в CI используется 3.13) и Inno Setup 6 с русским языковым файлом.

```powershell
rustup toolchain install stable-x86_64-pc-windows-msvc --profile minimal --component rustfmt
rustup override set stable-x86_64-pc-windows-msvc
python -m venv .venv
.\.venv\Scripts\Activate.ps1
python -m pip install -r tests/requirements.txt
```

## Только компиляция

```powershell
cargo build --release --locked --workspace
```

При стандартной конфигурации Cargo приложение находится в `target/release/asio-desktop.exe`, DLL — в `target/release/asio_link_driver.dll`. Эти файлы можно собрать без Inno Setup и Python.

## Переводы

[Языковые файлы](locales/README.md) встраиваются при сборке. Cargo сверяет переводы приложения и установщика с английским оригиналом. Для добавления языка создайте каталог с переводом и зарегистрируйте язык в разделе `[Languages]` установщика.

## Проверки и упаковка

```powershell
./package-desktop.ps1
```

Скрипт проверяет форматирование, собирает код в `target/native`, запускает Rust-тесты, проверяет ASIO DLL и окно DAW на имитаторах, затем проверяет FLAC и создаёт установщик и архив. Если Inno Setup установлен в другом месте, передайте `-Compiler 'D:\Tools\Inno Setup 6\ISCC.exe'`.

| Файл в `target/package/` | Назначение |
| --- | --- |
| `ASIO-Link-Pro-X-x64-Setup.exe` | Приложение, библиотеки времени выполнения и регистрация ASIO DLL |
| `ASIO-Link-Pro-X-x64.zip` | Приложение, DLL, библиотеки и лицензии без системной регистрации |
| `SHA256SUMS.txt` | SHA-256 обоих файлов |

Для проверки без упаковки выполните `./check-audio.ps1`. Ключ `-Profiles` принимает пути к дополнительным совместимым тестовым OAS с 32 каналами и единичным усилением. В проверках используются локальные TCP-соединения. Для тестов с железом нужна отдельная проверка в DAW.

Для обновления или повторной установки той же версии закройте ASIO Link Pro X и DAW, использующие его DLL. Запустите установщик поверх текущей версии. Настройки и профили сохраняются. При обновлении установщик по умолчанию оставляет WDM-драйвер без изменений.

## Установщик с ASIOVADPRO

По умолчанию скрипт загружает ASIOVADPRO 2016 и 2017 с раскладками 16 × 2 и 4 × 8. Для сборки без драйвера используйте `./package-desktop.ps1 -WithoutVad` без тега. Чтобы заранее скачать файлы и указать их путь вручную, выполните команды ниже.

```powershell
./fetch-vad.ps1
./package-desktop.ps1 -VadRoot ./vendor/ASIOVADPRO-2.4.4.2-x64
```

Из [фиксированной ревизии DirkoAudio](https://github.com/DirkoAudio/ASIOLinkProRepack/tree/365d8609c2e13308d30193d18f03df9da02dd7f8) загружаются обе раскладки 2017 года и исходные SYS, CAT и INF 4 × 8 версии 2016 года для x64. Скрипт восстанавливает INF 16 × 2 версии 2016 года из стереошаблона с исходным DriverVer. Его SHA-256 должен совпасть с оригинальным подписанным файлом. При сборке проверяются хеши всех файлов. Для проверки подписей через SignTool запустите `./check-vad-package.ps1`. Каталог `2016` обязателен.

При наличии обоих пакетов по умолчанию выбран 2016 год. Для смены версии при обновлении отметьте **Переустановить драйвер ASIOVADPRO**. Параметры командной строки — `/VAD=16x2` или `/VAD=4x8` вместе с `/VADYEAR=2016` или `/VADYEAR=2017`. Параметр `/VAD=skip` сохраняет текущий драйвер. При сбросе настройки текущего пользователя переносятся в `%LOCALAPPDATA%\AsioLinkRust\Backup-…`. Файлы OAS и записи остаются на месте.

## GitHub Actions

- Push в `master` или `main`, pull request и ручной запуск через **Actions → Windows x64 → Run workflow** создают артефакт сборки.
- Push тега вида `v0.5.0` запускает те же проверки, затем публикует установщик, ZIP и SHA-256 в GitHub Releases. Для публикации нужен доступ GitHub Actions к записи содержимого репозитория. Токен выдаётся GitHub автоматически.
- Перед публикацией скрипт проверяет файлы SYS, CAT и INF обоих драйверов внутри готового EXE. При ошибке сборка останавливается.

Общая версия всех четырёх пакетов задаётся в `[workspace.package]` корневого [Cargo.toml](Cargo.toml). После изменения версии выполните `cargo metadata --format-version 1 > $null` для обновления Cargo.lock. Убедитесь, что оба файла вошли в публикуемую ревизию. Ресурсы EXE, DLL и версия установщика берутся из версии пакетов. Тег должен совпадать с ней, включая префикс `v`. Для локальной проверки текущего тега используйте `./package-desktop.ps1 -Tag v0.5.0`.
