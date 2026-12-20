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

## Bundle ASIOVADPRO

The default installer omits the WDM driver. To include the 16 × 2 and 4 × 8 layout options, run the following commands.

```powershell
./fetch-vad.ps1
./package-desktop.ps1 -VadRoot ./vendor/ASIOVADPRO-2.4.4.2-x64
```

The download script fetches six INF, CAT and SYS files from a [pinned DirkoAudio revision](https://github.com/DirkoAudio/ASIOLinkProRepack/tree/365d8609c2e13308d30193d18f03df9da02dd7f8/installer_payload/variants). You can also point `-VadRoot` to an existing directory containing `16devices_2channels` and `4devices_8channels`. A SHA-256 mismatch stops the build. Run `./check-vad-package.ps1` to verify signatures separately with SignTool.

Packaging does not install the driver or change Windows settings. Both installer variants use the same output filenames.

## GitHub Actions

- Pushes to `master` or `main`, pull requests and manual runs from **Actions → Windows x64 → Run workflow** produce a build artifact.
- Pushing a tag such as `v0.1.5` runs the same checks and publishes the installer, ZIP and checksums to GitHub Releases. The release job needs write access to repository contents. GitHub provides the token automatically.
- To bundle the WDM driver, set the repository variable **BUNDLE_VAD** to `true` under **Settings → Secrets and variables → Actions → Variables**. If the variable is absent, the installer omits the WDM driver.

All four packages share the version in `[workspace.package]` in the root [Cargo.toml](Cargo.toml). After changing the version, run `cargo metadata --format-version 1 > $null` to update `Cargo.lock`. Include both files in the release revision.

The EXE, DLL and installer use the package version. The tag must match that version with a leading `v`. To check the current tag locally, run `./package-desktop.ps1 -Tag v0.1.5`.
