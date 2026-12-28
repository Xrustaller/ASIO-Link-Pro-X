[CmdletBinding()]
param([string[]]$Profiles = @())
$ErrorActionPreference = 'Stop'

$originalTargetDir = $env:CARGO_TARGET_DIR
$originalTestProfiles = $env:ASIO_TEST_PROFILES
$originalClientExe = $env:ASIO_TEST_CLIENT_EXE
$originalLocalAppData = $env:LOCALAPPDATA

# Resolve relative profiles before switching to the workspace root.
$profilePaths = foreach ($profileFile in $Profiles) {
    (Resolve-Path -LiteralPath $profileFile).Path
}

Push-Location $PSScriptRoot
try {
    $env:CARGO_TARGET_DIR = "$PSScriptRoot\target\native"
    cargo build --release --locked -j 1 -p asio-link-core -p asio-link-driver -p asio-desktop
    if ($LASTEXITCODE) { throw 'Release build failed' }

    # Keep test sessions and preferences separate from the user's live settings.
    $env:ASIO_TEST_PROFILES = $profilePaths -join ';'
    $env:ASIO_TEST_CLIENT_EXE = (Get-Command python.exe).Source
    $env:LOCALAPPDATA = "$PSScriptRoot\target\test-user"
    New-Item -ItemType Directory -Force $env:LOCALAPPDATA | Out-Null
    cargo test --release --locked -j 1
    if ($LASTEXITCODE) { throw 'Rust tests failed' }

    # These tests share the mock ASIO owner, switch UI languages or simulate
    # a full minute of audio. Keep hardware probes and benchmarks opt-in.
    $isolatedHostTests = @(
        'probe::mixer_tests::windows_stall_cannot_interrupt_the_daw'
        'probe::mixer_tests::wdm_reconnect_keeps_the_same_daw_and_first_sample'
        'probe::mixer_tests::guarded_wdm_stall_keeps_the_same_daw'
        'media::resample::tests::drift_and_first_impulse'
        'warm::tests::first_sample_after_idle'
    )
    $isolatedDesktopTests = @(
        'devices::windows_audio::tests::windows_devices_dialog_offline'
        'live::startup::failed_windows_setup_keeps_asio_running_and_retries_current_selection'
        'tests::recovery::idle_driver_reinit'
        'devices::tools::wdm_failure_survives_replacement_and_clean_stop'
        'live::wdm_delay_retry_uses_the_current_profile'
        'live::poll::format_change_tracks_the_settings_used_to_open_the_driver'
        'live::refresh::tests::service_matches_full_frame'
        'live::refresh::tests::stationary_peak_hint_and_falling_marker'
    )
    cargo test --release --locked -j 1 -p asio-link-host --lib -- --ignored --exact --test-threads=1 @isolatedHostTests
    if ($LASTEXITCODE) { throw 'Offline audio regression tests failed' }
    cargo test --release --locked -j 1 -p asio-desktop --lib -- --ignored --exact --test-threads=1 @isolatedDesktopTests
    if ($LASTEXITCODE) { throw 'Isolated desktop regression tests failed' }

    python -B tests/bridge.py @profilePaths
    if ($LASTEXITCODE) { throw 'ASIO/WDM bridge tests failed' }
    python -B tests/daw_window.py
    if ($LASTEXITCODE) { throw 'DAW window test failed' }
} finally {
    $env:CARGO_TARGET_DIR = $originalTargetDir
    $env:ASIO_TEST_PROFILES = $originalTestProfiles
    $env:ASIO_TEST_CLIENT_EXE = $originalClientExe
    $env:LOCALAPPDATA = $originalLocalAppData
    Pop-Location
}
