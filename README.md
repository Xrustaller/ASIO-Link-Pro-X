# ASIO Link Pro X v0.9.3

[**Русский**](README.ru.md) · [Download for Windows x64](https://github.com/Xrustaller/ASIO-Link-Pro-X/releases/download/v0.9.3/ASIO-Link-Pro-X-x64-Setup.exe) · [Release notes](https://github.com/Xrustaller/ASIO-Link-Pro-X/releases/tag/v0.9.3) · [Build](BUILD.md) · [Report a bug](https://github.com/Xrustaller/ASIO-Link-Pro-X/issues) · [Donate](https://dalink.to/xrustaller)

[![Windows x64](https://github.com/Xrustaller/ASIO-Link-Pro-X/actions/workflows/release.yml/badge.svg)](https://github.com/Xrustaller/ASIO-Link-Pro-X/actions/workflows/release.yml)
[![License MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

**ASIO Link Pro X** is a native audio patchbay for Windows 10 and 11 x64. Connect your ASIO interface, DAW, Windows apps and audio devices. For example, process a USB microphone in REAPER, send it to voice chat and listen to a separate mix on headphones.

**v0.9.3 improves audio recovery.** If the connection to ASIOVADPRO drops during a session, the mixer retries without restarting the DAW. The WASAPI tab now shows what caused interruptions on each device.

> [!NOTE]
> **Beta.** Bugs are possible. New profiles start with no connections.

![Four Windows inputs and four playback devices on the WASAPI tab](docs/wasapi.png)

*In this example, the USB microphone feeds HOST IN 1. HOST OUT 1/2 sends a stereo mix to the headphones.*

## What you can do

| Feature | How it works |
| --- | --- |
| ASIO routing | Set up to 64 inputs and 64 outputs independently. Connect one source to several destinations or mix several sources into one channel. The audio interface determines the physical channel count. |
| Virtual devices (ASIOVADPRO) | ASIOVADPRO exposes 16 stereo devices or 4 eight-channel devices per direction. Hover over a channel to see its current Windows name. |
| Windows devices (WASAPI) | Use up to four capture devices and four playback devices at once, with or without ASIOVADPRO. Each device provides a mono channel or its first stereo pair. You can enable [exclusive WASAPI playback](#wasapi) for each output separately. |
| Monitoring | Fixed-scale meters show signal level. A dark green line holds the peak for 0.7 seconds and falls over 0.9 seconds. Hover for the last peak in dBFS. A red border indicates overload. A cross marks an unavailable stream. On ASIOVADPRO channels it can also indicate a sample rate mismatch. |
| Recording | Record up to eight channels from **ASIO HOST OUT**, starting at channel 1, as 24-bit FLAC at the session sample rate. Physical output routing does not affect the recording. |
| Multiple ASIO clients | Connect additional ASIO applications to the primary session and assign their routes. They disconnect when that session ends. |
| LOOPER | Return **LOOPER OUT** to **LOOPER IN** one ASIO block later. Check the return path to avoid feedback. |
| NETWORK / NETWORK 2 | Each of the two independent network pairs can send and receive up to 16 channels over TCP. Use a trusted network. Audio is unencrypted. |

## How X differs from ASIO Link Pro 2.4.4.2

| | Original | ASIO Link Pro X |
| --- | --- | --- |
| Windows devices | Windows applications exchange audio through virtual ASIOVADPRO channels. | **WINDOWS IN** and **WINDOWS OUT** add direct WASAPI connections for microphones, headphones and speakers alongside the virtual channels. |
| Physical outputs | **ASIO DRIVER OUT MIX** combines the DAW return and hardware output mix. | Separate **ASIO HOST OUT** and **ASIO DRIVER OUT** rows. Send the DAW return or a direct input mix to any physical output, independently of Windows MIX. |
| DAW engine | The ASIO driver runs inside the host process. | The engine runs inside the DAW by default. A separate process is also available. |
| Floating-point overload | In a test with a virtual ASIO device the signal was clipped at ±1 before it reached the DAW. | Floating-point peaks above 0 dBFS reach the DAW. The final physical ASIO output is clipped at ±1. The meters show the peak before clipping. |
| Profiles | Eight named OAS slots. | A list of profile files, the last selection and per-DAW driver settings. Older OAS files get 1:1 hardware routes. X also supports ALP sessions and stores custom hardware routes in the profile. |
| Controls | Separate ASIO Link Pro Tool and mixer windows. | The main window includes Start and **Menu** (F4). Switch between English and Russian under **Menu → Language**. |

## Routing examples

**With a DAW**, select **ASIO Link Pro X** as the ASIO driver. On first use, choose the interface driver and click **OK**. The DAW controls start and stop. **Without a DAW**, select the interface and channel counts in **Menu**, click **Apply**, then **Start**.

| Goal | Connect these channels |
| --- | --- |
| Hear the DAW on speakers or headphones | **HOST OUT 1/2 → DRIVER OUT 1/2** |
| Record a microphone in the DAW | **DRIVER IN 1 → HOST IN 1** |
| Monitor that input directly | **HOST IN 1 → DRIVER OUT 1** and **DRIVER OUT 2** |
| Send a processed stereo mix to a Windows app | **HOST OUT 1/2 → MIX OUT 03 (1/2)**. Select **Mix 03** as the app’s recording device. |
| Pass Windows audio to another app without playing it on the interface | **SPEAKERS IN 08 (1/2) → HOST IN 15/16 → MIX OUT 03 (1/2)** in the 16 × 2 layout. |

Each **HOST IN** channel carries the sum of its sources. Give a source its own HOST channel to monitor it alone. Direct monitoring and the DAW return add together if both feed the same output.

<details>
<summary>Windows playback to Mix 03 with silent hardware outputs</summary>

![Speakers 08 feeds HOST IN 15 and 16 and Mix 03. DRIVER OUT is disconnected.](docs/mix03.png)

</details>

## WASAPI

### Connect Windows microphones, headphones or speakers

1. Select the ASIO driver for your interface. In **Menu (F4) → Routing tabs**, click **Windows audio devices…**.
2. Choose capture and playback devices and click **OK**. The **WASAPI** tab appears at the bottom of the mixer. Your default Windows device stays the same.
3. Drag a cable from **WINDOWS IN** to **HOST IN** or from **HOST OUT** to **WINDOWS OUT**. New devices start with no connections.

<details>
<summary>Choose devices and playback modes</summary>

![Four microphone slots and four playback slots](docs/windows-devices.png)

*In the example, headphones on output 01 use shared mode and speakers on output 04 use exclusive mode.*

</details>

| Goal | Connect these channels |
| --- | --- |
| Record a USB microphone in the DAW | **WINDOWS IN 01 (1) → HOST IN 1** |
| Hear the DAW return through Windows headphones | **HOST OUT 1/2 → WINDOWS OUT 01 (1/2)** |
| Monitor that microphone directly in both ears | Connect **HOST IN 1** to channels **1** and **2** of **WINDOWS OUT 01**. Turn off monitoring for that track in the DAW to avoid hearing it twice. |

**Exclusive playback (optional).** Lower the level in your DAW first. [Windows software volume and mute controls](https://learn.microsoft.com/en-us/windows/win32/coreaudio/endpoint-volume-controls) may have no effect. In **Windows audio devices…**, check **Exclusive** next to one playback device and save the profile. Other apps may lose access to that device. If it cannot open, the mixer retries in exclusive mode only. Clear the checkbox to return to shared playback.

This sends the selected output around the shared Windows mixer. It can keep a second copy out of a [standard loopback recording](https://learn.microsoft.com/en-us/windows/win32/coreaudio/loopback-recording). It may also interrupt VR audio that relies on loopback. Discord and other recorders can still capture audio through other paths.

**Formats and synchronization.** Devices can run at different sample rates. The mixer supports 16-, 24- and 32-bit PCM and floating-point audio. Each stream follows the ASIO clock independently. If a device runs short of data, the mixer can temporarily increase its buffer. The ASIO sample rate and buffer size stay the same.

**Device status.** Hover over a channel to see the device name, sample rate and estimated latency. Exclusive outputs also show **Exclusive**. A dash means Windows has not reported the format yet. After an interruption, the tooltip lists underruns, overflows, queue trims and WASAPI gaps. The warning clears when playback or capture recovers. The counters remain available.

Switching to NETWORK or LOOPER keeps the audio running. To hide WASAPI, clear all devices in the selection dialog.

Editing a cable keeps the meters running. Reconnecting a device clears only its own peaks. If a device disconnects, its input goes silent or its output stops accepting audio. ASIO and the other devices keep running. The mixer reconnects automatically and discards audio left over from the previous session.

Save your profile. Windows device assignments, playback modes and routes are stored locally for your Windows account, separately from OAS and ALP files. Use **Save As** to copy them to another profile. Replacing a device in settings prompts you to remove only that device’s connections.

## Controls and diagnostics

- **Connections** — drag from a channel to add a cable, drag a cable to move one end, or double-click the line to remove it. Drag a latency knob up or down to change its value.
- **Profiles** — Ctrl+N creates a profile when no ASIO session is open. Ctrl+O opens a profile, Ctrl+S saves it and Ctrl+Shift+S saves it under a new name. Ctrl+Z undoes up to 20 changes. The first in-place save that extends an older profile creates a `.bak` copy.
- **Recording** — click **●** to choose a FLAC file. Click **■** to stop.
- **Tools** — test routes while stopped, open the ASIO control panel, manage clients or run WDM diagnostics. **Menu → Monitoring** shows processing times, period overruns and missed client blocks.
- **Routing tabs** — enable NETWORK, LOOPER and NETWORK 2 separately. WASAPI appears when you select a Windows device. When no tabs are visible, the main mixer fills the window.
- **System tray** — **×** hides the mixer. Right-click the tray icon for status and **Open**. **Exit** is available in standalone mode.
- **Updates** — check GitHub manually or at startup under **Menu → Updates**. Installation is manual.

## Engine and driver options

**Inside the DAW** uses a direct ASIO callback. A slow callback delays the block, and a driver crash can close the DAW. **Separate process** lets independent routes continue if the DAW stalls, with extra communication between processes. **Menu → ASIO driver and engine → Run engine inside DAW** takes effect after a DAW restart.

The mixer skips unnecessary work on silent WDM inputs. Additional ASIO clients send only the MIX channels they use. When a meter changes, the mixer redraws only the affected rows and cables.

**WDM recovery.** If ASIOVADPRO disconnects during a session, the mixer keeps your routes and delays while it retries. Virtual channels may fall silent until the connection returns. After a slow driver call, the mixer temporarily moves WDM transfers to a separate thread. Open **Tools → WDM diagnostics** to see reconnect attempts and the last error.

If the saved ASIO device is still starting up when the DAW opens, X retries for a limited time. It also responds to driver resets and changes in buffer size or sample rate.

The x64 installer registers the ASIO DLL. The [portable ZIP](https://github.com/Xrustaller/ASIO-Link-Pro-X/releases/download/v0.9.3/ASIO-Link-Pro-X-x64.zip) supports standalone use without registration and does not include WDM drivers. **ASIOVADPRO** provides the virtual SPEAKERS IN and MIX OUT channels. The installer includes **2016 (2.4.3.1)** by default and **2017 (2.4.4.2)** as an option. Windows may block the 2017 driver with Code 52.

## Screenshots

<details>
<summary>Routing, 64 channels, LOOPER and the expanded mixer</summary>

![Selected connection from ASIO HOST OUT 08 to the second channel of ASIOVADPRO MIX OUT 03](docs/routing.png)

*The white cable is selected. The status bar identifies both ends of the connection.*

![64 ASIO inputs and outputs in a single view](docs/channels64.png)
![LOOPER routing with NETWORK and NETWORK 2 visible](docs/looper.png)
![Main mixer with routing tabs hidden](docs/mixer.png)

</details>

<details>
<summary>Settings and About</summary>

![ASIO driver, engine mode, startup settings and monitoring](docs/settings.png)
![About ASIO Link Pro X v0.9.3](docs/about.png)

</details>

## Credits and license

**Xrustaller** developed this independent Rust port with assistance from **GPT-6.3 Astra**. John Shield / O Deus Audio developed the original ASIO Link Pro.

[Build guide](BUILD.md) · [MIT license](LICENSE) · [Third-party notices](THIRD_PARTY.md)
