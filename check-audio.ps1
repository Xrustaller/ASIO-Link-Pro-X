[CmdletBinding()]
param([string[]]$Profiles = @())
$ErrorActionPreference='Stop'
$oldTarget=$env:CARGO_TARGET_DIR
$originalProfiles=$env:ASIO_TEST_PROFILES
$originalClient=$env:ASIO_TEST_CLIENT_EXE
$originalLocal=$env:LOCALAPPDATA
$paths=foreach($file in $Profiles){(Resolve-Path -LiteralPath $file).Path}
Push-Location $PSScriptRoot
try {
    $env:CARGO_TARGET_DIR="$PSScriptRoot\target\native"
    cargo build --release --locked -j 1 -p asio-link-core -p asio-link-driver -p asio-desktop
    if($LASTEXITCODE){throw 'Release build failed'}
    $env:ASIO_TEST_PROFILES=$paths -join ';'
    $env:ASIO_TEST_CLIENT_EXE=(Get-Command python.exe).Source
    $env:LOCALAPPDATA="$PSScriptRoot\target\test-user"
    New-Item -ItemType Directory -Force $env:LOCALAPPDATA | Out-Null
    cargo test --release --locked -j 1
    if($LASTEXITCODE){throw 'Rust tests failed'}
    # These tests share the mock ASIO owner, switch UI languages or simulate
    # a full minute of audio. Keep hardware probes and benchmarks opt-in.
    $hostChecks = @(
        'probe::mixer_tests::windows_stall_cannot_interrupt_the_daw'
        'media::resample::tests::drift_and_first_impulse'
        'warm::tests::first_sample_after_idle'
    )
    $desktopChecks = @(
        'devices::windows_audio::tests::windows_devices_dialog_offline'
        'live::startup::failed_windows_setup_keeps_asio_running_and_retries_current_selection'
        'tests::recovery::idle_driver_reinit'
        'devices::tools::wdm_failure_survives_replacement_and_clean_stop'
        'live::wdm_delay_retry_uses_the_current_profile'
        'live::poll::format_change_tracks_the_settings_used_to_open_the_driver'
        'live::refresh::tests::service_matches_full_frame'
        'live::refresh::tests::stationary_peak_hint_and_falling_marker'
    )
    cargo test --release --locked -j 1 -p asio-link-host --lib -- --ignored --exact --test-threads=1 @hostChecks
    if($LASTEXITCODE){throw 'Offline audio regression tests failed'}
    cargo test --release --locked -j 1 -p asio-desktop --lib -- --ignored --exact --test-threads=1 @desktopChecks
    if($LASTEXITCODE){throw 'Isolated desktop regression tests failed'}
    python -B tests/bridge.py @paths
    if($LASTEXITCODE){throw 'ASIO/WDM bridge tests failed'}
    python -B tests/daw_window.py
    if($LASTEXITCODE){throw 'DAW window test failed'}
} finally {
    $env:CARGO_TARGET_DIR=$oldTarget
    $env:ASIO_TEST_PROFILES=$originalProfiles
    $env:ASIO_TEST_CLIENT_EXE=$originalClient
    $env:LOCALAPPDATA=$originalLocal
    Pop-Location
}
