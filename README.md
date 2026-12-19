# ASIO Link Pro X

[![Windows x64](https://github.com/Xrustaller/ASIO-Link-Pro-X/actions/workflows/release.yml/badge.svg)](https://github.com/Xrustaller/ASIO-Link-Pro-X/actions/workflows/release.yml)
[![License MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

[Русский](README.ru.md) · [Releases](https://github.com/Xrustaller/ASIO-Link-Pro-X/releases) · [Build](BUILD.md) · [Report a bug](https://github.com/Xrustaller/ASIO-Link-Pro-X/issues)

**ASIO Link Pro X** is an independent Rust port of ASIO Link Pro for Windows 10 and 11 x64. Route audio between your ASIO interface, Windows applications and a DAW using a native Win32 patchbay.

> [!WARNING]
> **Beta software. Bugs are possible.** Back up your profiles and lower the monitoring volume before first use.

**Xrustaller** developed the Rust port with assistance from **GPT-6.3 Astra**. The original ASIO Link Pro was developed by John Shield / O Deus Audio.

![ASIO Link Pro X routing matrix](docs/routing.png)
*Example routing with LOOPER enabled. A new profile starts with no connections.*

## Features

- Up to 64 ASIO inputs and 64 outputs, with independent channel counts.
- ASIOVADPRO virtual devices in 16 × 2 and 4 × 8 layouts. Hover over a channel to see its Windows device name.
- OAS profiles, automatic restoration of the last selected profile and separate settings for each DAW.
- Level meters, FLAC recording, multiple clients, LOOPER and two pairs of network racks.
- Native Win32 interface in English and Russian.

## Getting started

1. Download the [x64 installer](https://github.com/Xrustaller/ASIO-Link-Pro-X/releases) to register the ASIO DLL for your DAW. The ZIP lets you run the application without registration.
2. Open Settings (**F4**) and select your audio interface’s ASIO driver. Windows audio routing requires ASIOVADPRO. If it is not installed, clear **ASIO + ASIOVADPRO**.
3. Choose the input and output channel counts and select **Apply**.
4. For standalone use, select **Start**. To use a DAW, select **ASIO Link Pro X** in its audio settings. The DAW then controls when ASIO starts and stops.
5. Open an OAS profile or drag between channels to create routes. Double-click a cable to remove it. Drag a knob vertically to adjust latency.

## Settings and updates

By default, the app checks GitHub for updates at startup. In Settings, you can clear **Check for updates at startup** or run a manual check. You install updates manually.

<details>
<summary>Settings · F4</summary>

![ASIO Link Pro X settings](docs/settings.png)

</details>

<details>
<summary>About</summary>

![About ASIO Link Pro X](docs/about.png)

</details>

## Keyboard shortcuts

| Action | Shortcut |
| --- | --- |
| Settings and language | F4 |
| New / open profile | Ctrl+N / Ctrl+O |
| Save / save as | Ctrl+S / Ctrl+Shift+S |
| Undo | Ctrl+Z |

Compatibility with your audio interface and DAW depends on the driver. While ASIO is running, the LOOPER and NETWORK 2 tabs show profile routes in read-only mode. Stop ASIO to edit them.

[Build and release guide](BUILD.md) · [MIT license](LICENSE) · [Third-party notices](THIRD_PARTY.md)
