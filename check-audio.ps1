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
