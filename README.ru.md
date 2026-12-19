# ASIO Link Pro X

[![Windows x64](https://github.com/Xrustaller/ASIO-Link-Pro-X/actions/workflows/release.yml/badge.svg)](https://github.com/Xrustaller/ASIO-Link-Pro-X/actions/workflows/release.yml)
[![License MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

[English](README.md) · [Релизы](https://github.com/Xrustaller/ASIO-Link-Pro-X/releases) · [Сборка](BUILD.ru.md) · [Сообщить об ошибке](https://github.com/Xrustaller/ASIO-Link-Pro-X/issues)

**ASIO Link Pro X** — независимый перенос ASIO Link Pro на Rust для Windows 10 и 11 x64. Приложение соединяет аудиоинтерфейс ASIO, программы Windows и DAW в одной матрице маршрутизации.

> [!WARNING]
> **Бета-версия. Возможны ошибки.** Перед первым запуском сохраните копию профиля и уменьшите громкость мониторинга.

Автор Rust-порта — **Xrustaller**. Перенос выполнен с помощью **GPT-6.3 Astra**. Оригинальный ASIO Link Pro разработал John Shield / O Deus Audio.

![Матрица маршрутизации ASIO Link Pro X](docs/routing.png)

## Возможности

- До 64 входов и 64 выходов ASIO. Число каналов в каждом направлении задаётся отдельно.
- Виртуальные устройства ASIOVADPRO в режимах 16 × 2 и 4 × 8. При наведении на канал видно его имя в Windows.
- Профили OAS, восстановление выбранного профиля и отдельные настройки для DAW.
- Мониторинг уровней, запись во FLAC, Multi-client, LOOPER и две пары сетевых шин.
- Нативный интерфейс Win32 на русском и английском языках.

## Первый запуск

1. Скачайте установщик x64 со [страницы релизов](https://github.com/Xrustaller/ASIO-Link-Pro-X/releases). Он регистрирует ASIO DLL для DAW. ZIP позволяет запустить приложение без регистрации.
2. Выберите физический ASIO-драйвер в настройках. Если ASIOVADPRO не установлен, снимите флажок **ASIO + ASIOVADPRO**. Для звука Windows нужен этот драйвер.
3. Укажите число входов и выходов. Нажмите **Применить**, затем **Старт**. В DAW выберите **ASIO Link Pro X**.
4. Откройте профиль или протяните мышью связь между каналами. Новый профиль пуст. Двойной щелчок по линии удаляет связь. Чтобы изменить задержку, потяните крутилку вверх или вниз.

<details>
<summary>Настройки · F4</summary>

![Настройки ASIO Link Pro X](docs/settings.png)

</details>

| Действие | Клавиши |
| --- | --- |
| Настройки и выбор языка | F4 |
| Создать или открыть профиль | Ctrl+N / Ctrl+O |
| Сохранить / сохранить как | Ctrl+S / Ctrl+Shift+S |
| Отменить изменение | Ctrl+Z |

Совместимость с конкретной картой и DAW зависит от драйвера. При активной сессии дополнительные вкладки LOOPER и NETWORK 2 показывают маршруты профиля в режиме просмотра. Для редактирования остановите ASIO.

[Инструкция по сборке и выпуску релиза](BUILD.ru.md) · [Лицензия MIT](LICENSE) · [Сторонние компоненты](THIRD_PARTY.md)
