# Building ASIO Link Pro X

[Русский](BUILD.ru.md) · [Project overview](README.md) · [GitHub Actions](.github/workflows/release.yml)

Run the commands below from the repository root in PowerShell 7.2 or later on Windows x64. You can build and test the project without installing or registering audio drivers.

## Prerequisites

- Visual Studio 2022 Build Tools with the Desktop development with C++ workload, MSVC x64, Windows SDK and x64 Visual C++ redistributable files.
- Rust via rustup with the x64 MSVC toolchain and rustfmt.
- For tests, install x64 Python with pip. CI uses Python 3.13. Packaging also requires Inno Setup 6 with the Russian language file.

```powershell
rustup toolchain install stable-x86_64-pc-windows-msvc --profile minimal --component rustfmt
rustup override set stable-x86_64-pc-windows-msvc
python -m venv .venv
.\.venv\Scripts\Activate.ps1
python -m pip install -r tests/requirements.txt
```

## Build the application and DLL

```powershell
cargo build --release --locked --workspace
```

With the default Cargo configuration, the application is at `target/release/asio-desktop.exe` and the DLL is at `target/release/asio_link_driver.dll`. This step does not require Python or Inno Setup.

## Translations

The [language catalogs](locales/README.md) are embedded at build time. Cargo checks the application and installer translations against English. To add a language, create its catalog and register it in the installer's `[Languages]` section.

## Test and package

```powershell
./package-desktop.ps1
```

The script checks formatting, builds into `target/native`, runs the Rust tests, exercises the ASIO DLL and DAW window with simulated devices, and verifies FLAC recordings. It then creates the installer and ZIP archive. If Inno Setup is installed in a custom location, pass `-Compiler 'D:\Tools\Inno Setup 6\ISCC.exe'`.

| File in `target/package/` | Contents |
| --- | --- |
| `ASIO-Link-Pro-X-x64-Setup.exe` | Installs the application and runtime libraries and registers the ASIO DLL |
| `ASIO-Link-Pro-X-x64.zip` | Application, DLL, runtime libraries and licenses without system registration |
| `SHA256SUMS.txt` | SHA-256 checksums for both files |

Run `./check-audio.ps1` to test without packaging. The optional `-Profiles` parameter accepts paths to compatible 32-channel OAS test profiles with unity gain. The tests use local TCP connections. Verify physical audio hardware separately in your DAW.

The installer updates existing installations in place and supports reinstalling the same version. Close ASIO Link Pro X and DAWs using its DLL first. Updates keep user settings and profiles. The bundled installer defaults to leaving the WDM driver unchanged during an upgrade.

## Audio regression checks and timings

`./check-audio.ps1` runs the isolated checks for WDM recovery, pending delay edits, mixer repaints, network clock drift and the first impulse after a minute of simulated silence. These tests run separately from the main suite because some share a mock ASIO device.

To measure individual stages, run the following release tests one at a time on an idle machine. They use synthetic audio and require no driver registration.

```powershell
cargo test --locked --release -p asio-link-host --lib -- --ignored --test-threads=1 --nocapture measure_desktop_mixer measure_direct_roundtrip measure_looper measure_receive measure_crc
cargo test --locked --release -p asio-link-core --test wdm -- --ignored --test-threads=1 --nocapture measure_sparse_capture
```

Compare runs on the same machine with matching sample rates, buffer sizes and channel counts. The IPC round trip here excludes thread scheduling. For a live session, also check missed returns, processing overruns and WDM timeouts in both engine modes.

## Bundle ASIOVADPRO

The packaging script downloads ASIOVADPRO 2016 and 2017 with both 16 × 2 and 4 × 8 layouts by default. For an untagged local build without drivers, use `./package-desktop.ps1 -WithoutVad`. To prefetch the files and provide the package directory explicitly, run the following commands.

```powershell
./fetch-vad.ps1
./package-desktop.ps1 -VadRoot ./vendor/ASIOVADPRO-2.4.4.2-x64
```

The [pinned DirkoAudio revision](https://github.com/DirkoAudio/ASIOLinkProRepack/tree/365d8609c2e13308d30193d18f03df9da02dd7f8) supplies the 2017 layouts and the original 2016 x64 SYS, CAT and 4 × 8 INF. The script restores the 2016 16 × 2 INF from the stereo template using the original DriverVer. Its SHA-256 must match the original signed file. The build checks all package hashes. Run `./check-vad-package.ps1` for separate SignTool checks. The `2016` subdirectory is required.

With both packages, setup defaults to 2016. Select **Reinstall the ASIOVADPRO driver** to change the version or layout. Windows recreates the audio devices, which may reset custom names and device assignments. Setup verifies the layout and attempts to restore the previous driver if installation fails.

Use `/VAD=16x2` or `/VAD=4x8` with `/VADYEAR=2016` or `/VADYEAR=2017`. Use `/VAD=skip` to keep the current driver. The optional settings reset backs up the current user's settings under `%LOCALAPPDATA%\AsioLinkRust\Backup-…` and leaves OAS files and recordings in place.

Packaging does not install the driver or change Windows settings. Both installer variants use the same output filenames.

## GitHub Actions

- Pushes to `master` or `main`, pull requests and manual runs from **Actions → Windows x64 → Run workflow** produce a build artifact.
- Pushing a tag such as `v0.7.0` runs the same checks and publishes the installer, ZIP and checksums to GitHub Releases. The release job needs write access to repository contents. GitHub provides the token automatically.
- Before publishing, the build verifies the SYS, CAT and INF files for both drivers inside the compiled installer. Missing or mismatched files fail the build.

All four packages share the version in `[workspace.package]` in the root [Cargo.toml](Cargo.toml). After changing the version, run `cargo metadata --format-version 1 > $null` to update `Cargo.lock`. Include both files in the release revision.

The EXE, DLL and installer use the package version. The tag must match that version with a leading `v`. To check the current tag locally, run `./package-desktop.ps1 -Tag v0.7.0`.
