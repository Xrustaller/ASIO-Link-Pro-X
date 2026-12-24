# ASIO Link Pro X v0.7.0

[![Windows x64](https://github.com/Xrustaller/ASIO-Link-Pro-X/actions/workflows/release.yml/badge.svg)](https://github.com/Xrustaller/ASIO-Link-Pro-X/actions/workflows/release.yml)
[![License MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

[Русский](README.ru.md) · [Releases](https://github.com/Xrustaller/ASIO-Link-Pro-X/releases) · [Build](BUILD.md) · [Report a bug](https://github.com/Xrustaller/ASIO-Link-Pro-X/issues) · [Donate](https://dalink.to/xrustaller)

**ASIO Link Pro X** is an independent Rust port of ASIO Link Pro for Windows 10 and 11 x64. Route audio between your ASIO interface, Windows applications and a DAW using a native Win32 patchbay.

> [!WARNING]
> **Beta software. Bugs are possible.** Back up your profiles and lower the monitoring volume before first use.

**Xrustaller** developed the Rust port with assistance from **GPT-6.3 Astra**. The original ASIO Link Pro was developed by John Shield / O Deus Audio.

![ASIO HOST OUT 08 connected to channel 2 of ASIOVADPRO MIX OUT 03](docs/routing.png)

*The white line marks the selected route. The status bar shows its source, destination and channel. New profiles start with no connections.*

## Features

- Up to 64 ASIO inputs and 64 outputs, with independent channel counts.
- ASIOVADPRO virtual devices in 16 × 2 and 4 × 8 layouts. Hover over a channel to see its Windows device name.
- OAS routing profiles and ALP sessions. The app remembers the last profile and restores DAW settings for the selected driver.
- Fixed-scale level meters, FLAC recording, multiple ASIO clients, LOOPER and two independent network connections.
- Native Win32 interface in English and Russian.

## Getting started

1. Download the [x64 installer](https://github.com/Xrustaller/ASIO-Link-Pro-X/releases) to register the ASIO DLL for your DAW. The ZIP lets you run the application without registration.

   On first installation, Setup suggests the Windows display language or English if unavailable. The app uses the language you select in Setup until you change it in **Menu → Language**. Upgrades preserve your in-app choice.

2. **In a DAW**, select **ASIO Link Pro X** in the DAW’s audio settings. On first use, select your interface’s ASIO driver and click **OK**. Setup continues automatically. The DAW controls when ASIO starts and stops, and the app remembers the driver for that DAW.
3. **In standalone mode**, open **Menu** (**F4**), select the driver and channel counts, and click **Apply**. Then select **Start**.
4. Windows audio routing requires ASIOVADPRO. If it is not installed, clear **Enable ASIOVADPRO** before confirming the driver selection.
5. Use the profile menu to create or open a profile. Drag from a channel to add a connection. Drag the cable itself to move one end. Double-click a cable to remove it. Drag a latency knob up or down to adjust the delay.

## Main window

| Control | What it does |
| --- | --- |
| **Menu** (F4) | Select the driver, sample rate, buffer size, channel counts and engine mode. The right column contains startup options, language, audio tests and updates. |
| **Tools** | Test routes while ASIO is stopped. While running, open the driver control panel or view ASIO clients. WDM diagnostics are available with ASIOVADPRO enabled. |
| **● / ■** | Click the red circle to record FLAC. Click the square on the red button to stop recording. |
| **DAW** | The host controls the audio session. Release the driver in the DAW to stop ASIO. |

With 64 inputs and outputs selected, all channels fit in a single view. Labels retain a minimum font size in compact windows. The audio interface driver determines the channel counts for **ASIO DRIVER IN** and **ASIO DRIVER OUT**.

### Hardware outputs

**ASIO HOST OUT** shows DAW returns and any signals routed into the output mix. To hear the DAW in a new profile, connect **ASIO HOST OUT 1/2** to **ASIO DRIVER OUT 1/2**. For direct monitoring, connect **ASIO HOST IN** to **ASIO DRIVER OUT**. If the DAW also returns the same signal, the two paths add together.

If **SPEAKERS IN** and **DRIVER IN** feed the same **HOST IN** channel, dragging **SPEAKERS IN** to **DRIVER OUT** sends that channel’s entire mix to the hardware output. Both inputs stay connected to the DAW. To monitor only one source, give it a separate HOST channel.

**ASIOVADPRO MIX OUT** works independently of the hardware outputs. For example, in the 16 × 2 layout you can route **ASIO HOST IN 15/16** to channels **1/2** of **ASIOVADPRO MIX OUT 03** with the speakers disconnected.

<details>
<summary>Route SPEAKERS IN 08 to MIX OUT 03 without playing through the audio interface</summary>

![SPEAKERS IN 08 routed through ASIO HOST IN 15 and 16 to MIX OUT 03, with no connections to ASIO DRIVER OUT](docs/mix03.png)

</details>

Older OAS profiles and ALP sessions open with 1:1 hardware connections. Files retain their original format until you edit those connections. On the first in-place save in the extended format, the app keeps a backup alongside the file (for example, `PATCH.OAS.bak`). The new routes are stored in the profile itself. To use an older version of the app, restore a copy of the backup with the `.bak` suffix removed.

<details>
<summary>64 inputs and 64 outputs under DAW control</summary>

![Demo profile with 64 ASIO inputs and outputs](docs/channels64.png)

</details>

## DAW engine modes

By default, the engine and patchbay run inside your DAW. To use a separate process, clear **Menu → ASIO driver and engine → Run engine inside DAW** and restart the DAW. Updates preserve your saved choice. Standalone operation stays separate. Both modes use the same profiles and routing.

In embedded mode the primary DAW receives the mix directly on the ASIO thread. A slow DAW callback delays the entire block. In a separate process, independent routes can keep working if the DAW stalls. Invited clients use buffered communication in both modes and disconnect when the primary session ends.

In embedded mode a driver crash can also close the DAW. Stop recordings and save edits before quitting. Close the DAW before updating the DLL.

## ASIOVADPRO and upgrades

To keep your current driver and channel layout, leave **Reinstall the ASIOVADPRO driver** unchecked. To switch between **16 × 2** and **4 × 8**, select this option and choose the new layout. Setup recreates the virtual devices and checks their channel counts.

The [v0.7.0 installer](https://github.com/Xrustaller/ASIO-Link-Pro-X/releases/tag/v0.7.0) includes both ASIOVADPRO versions. **2016 (2.4.3.1)** is the default. Both versions support 16 stereo devices or 4 eight-channel devices. If Windows blocks **2017 (2.4.4.2)** with **Code 52**, run setup again, select **Reinstall the ASIOVADPRO driver** and choose **2016**.

**Reset ASIO Link Pro X settings** is optional. It backs up preferences under `%LOCALAPPDATA%\AsioLinkRust\Backup-…` and resets startup settings and DAW selections. Profile files and recordings are kept.

## Mixer and monitoring

- A dark green line holds each channel’s peak for 0.7 seconds, then falls smoothly over 0.9 seconds. Hover over the channel to see the last peak in dBFS, even after the line disappears.
- **ASIO DRIVER OUT** clips the final sum at 0 dBFS before sending it to the audio interface. The meters and overload counter use the peak before clipping. A red border marks peaks above 0 dBFS.
- A cross marks an unavailable stream or a format mismatch. For Windows audio issues, open **Tools → WDM diagnostics**.
- In **Menu → Monitoring**, check processing times, period overruns and missed client blocks. If you hear crackling with a small buffer, try a larger buffer in the ASIO control panel.
- Enable **NETWORK**, **LOOPER** and **NETWORK 2** separately under **Menu → Routing tabs**. Turn all three off to expand the main mixer. Stop ASIO to edit LOOPER and NETWORK 2 routes.

<details>
<summary>LOOPER routing example</summary>

![LOOPER connections and all three tabs](docs/looper.png)

</details>

<details>
<summary>Mixer with all three tabs disabled</summary>

![Expanded mixer without the lower panel](docs/mixer.png)

</details>

## Menu and updates

**×** hides the main window in the system tray. Click the tray icon to restore it. Double-click the title bar to maximize or restore the window. To quit in standalone mode, choose **Menu → Exit**. When a DAW controls ASIO, **Close menu** leaves the session running.

By default, the app checks GitHub for updates at startup. Under **Menu → Updates**, you can clear **Check for updates at startup** or run a manual check. You install updates manually.

<details>
<summary>Menu · F4</summary>

![ASIO Link Pro X settings](docs/settings.png)

</details>

<details>
<summary>About</summary>

![About ASIO Link Pro X](docs/about.png)

</details>

## Keyboard shortcuts

| Action | Shortcut |
| --- | --- |
| Menu and language | F4 |
| New / open profile | Ctrl+N / Ctrl+O |
| Save / save as | Ctrl+S / Ctrl+Shift+S |
| Undo (up to 20 changes) | Ctrl+Z |

[Build and release guide](BUILD.md) · [MIT license](LICENSE) · [Third-party notices](THIRD_PARTY.md)
