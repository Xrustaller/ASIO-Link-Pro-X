#Requires -Version 7.2
[CmdletBinding()]
param(
    [string[]]$Profiles = @(),
    [string]$VadRoot,
    [string]$Compiler = "$([Environment]::GetFolderPath('ProgramFilesX86'))\Inno Setup 6\ISCC.exe",
    [string]$Tag
)
$ErrorActionPreference = 'Stop'
$paths = foreach ($file in $Profiles) { (Resolve-Path -LiteralPath $file).Path }
if ($VadRoot) { $VadRoot = (Resolve-Path -LiteralPath $VadRoot).Path }
$oldTarget = $env:CARGO_TARGET_DIR
Push-Location $PSScriptRoot
try {
    $env:CARGO_TARGET_DIR = "$PSScriptRoot\target\native"
    $meta = cargo metadata --locked --format-version 1 --no-deps | ConvertFrom-Json
    if ($LASTEXITCODE) { throw 'Cargo metadata failed' }
    $versions = @($meta.packages.version | Sort-Object -Unique)
    if ($versions.Count -ne 1 -or $versions[0] -notmatch '^\d+\.\d+\.\d+$') { throw 'Expected one workspace version X.Y.Z' }
    $version = $versions[0]
    if ($Tag -and $Tag -cne "v$version") { throw "Expected tag v$version, got $Tag" }
    if (!(Test-Path -LiteralPath $Compiler)) { $Compiler = (Get-Command ISCC.exe).Source }
    $defines = @("/DReleaseVersion=$version")
    if ($VadRoot) {
        $packages = & ./check-vad-package.ps1 -Root $VadRoot -HashesOnly
        if (@($packages).Count -eq 4) { $defines += "/DLegacyVad=$VadRoot\2016" }
        elseif (@($packages).Count -ne 2) { throw 'Both ASIOVADPRO layouts required' }
        $defines += "/DVad=$VadRoot"
    }
    cargo fmt --all -- --check
    if ($LASTEXITCODE) { throw 'Formatting failed' }
    & ./check-audio.ps1 -Profiles $paths
    python -B tests/onset.py
    if ($LASTEXITCODE) { throw 'Detector tests failed' }
    python -B tests/onset.py --integration
    if ($LASTEXITCODE) { throw 'Offline FLAC capture failed' }

    $crt = Get-ChildItem 'C:\Program Files*\Microsoft Visual Studio\*\*\VC\Redist\MSVC\*\x64\Microsoft.VC*.CRT\vcruntime140.dll' |
        Sort-Object { [version]$_.VersionInfo.FileVersionRaw } -Descending | Select-Object -First 1
    if (!$crt) { throw 'MSVC x64 CRT redistributables missing' }
    $runtime = New-Item -ItemType Directory -Force -Path 'target/package-runtime'
    $stage = New-Item -ItemType Directory -Force -Path 'target/portable'
    $out = New-Item -ItemType Directory -Force -Path 'target/package'
    foreach ($dll in 'vcruntime140.dll','vcruntime140_1.dll') {
        $path = Join-Path $crt.DirectoryName $dll
        if ((Get-AuthenticodeSignature -LiteralPath $path).Status -ne 'Valid') {throw "Invalid signature: $path"}
        Copy-Item -LiteralPath $path -Destination $runtime.FullName -Force
        Copy-Item -LiteralPath $path -Destination $stage.FullName -Force
    }
    Copy-Item 'target/native/release/asio-desktop.exe' "$stage/ASIO Link Pro X.exe" -Force
    Copy-Item 'target/native/release/asio_link_driver.dll','LICENSE','THIRD_PARTY.md','docs/windows-rs-LICENSE.txt' $stage.FullName -Force
    Copy-Item 'host/vendor/r8brain/License.txt' "$stage/r8brain-LICENSE.txt" -Force
    $files = 'ASIO Link Pro X.exe','asio_link_driver.dll','vcruntime140.dll','vcruntime140_1.dll','LICENSE','THIRD_PARTY.md','windows-rs-LICENSE.txt','r8brain-LICENSE.txt'
    $zip = "$out/ASIO-Link-Pro-X-x64.zip"
    Compress-Archive -LiteralPath ($files | ForEach-Object { Join-Path $stage.FullName $_ }) -DestinationPath $zip -Force
    & $Compiler /Q @defines desktop/AsioLinkRust.iss
    if ($LASTEXITCODE) { throw 'Installer compilation failed' }
    $setup = "$out/ASIO-Link-Pro-X-x64-Setup.exe"
    foreach ($file in $setup,"$stage/ASIO Link Pro X.exe","$stage/asio_link_driver.dll") {
        $actual = (Get-Item -LiteralPath $file).VersionInfo.FileVersionRaw.ToString(3)
        if ($actual -ne $version) { throw "Unexpected version $actual in $file" }
    }
    $checks = foreach ($file in $setup,$zip) {
        "$((Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash)  $(Split-Path $file -Leaf)"
    }
    $checks | Set-Content -LiteralPath "$out/SHA256SUMS.txt" -Encoding ascii
    $checks
} finally {
    $env:CARGO_TARGET_DIR = $oldTarget
    Pop-Location
}
