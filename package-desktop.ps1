#Requires -Version 7.2
[CmdletBinding()]
param(
    [string[]]$Profiles = @(),
    [string]$VadRoot,
    [switch]$WithoutVad,
    [string]$Compiler = "$([Environment]::GetFolderPath('ProgramFilesX86'))\Inno Setup 6\ISCC.exe",
    [string]$Tag
)
$ErrorActionPreference = 'Stop'

$profilePaths = foreach ($file in $Profiles) { (Resolve-Path -LiteralPath $file).Path }
if ($WithoutVad -and ($Tag -or $VadRoot)) { throw '-WithoutVad is only for untagged builds without -VadRoot' }
if ($VadRoot) { $VadRoot = (Resolve-Path -LiteralPath $VadRoot).Path }
$originalTargetDir = $env:CARGO_TARGET_DIR
Push-Location $PSScriptRoot
try {
    $env:CARGO_TARGET_DIR = "$PSScriptRoot\target\native"
    # Match the tag to the single version embedded in every workspace binary.
    $workspace = cargo metadata --locked --format-version 1 --no-deps | ConvertFrom-Json
    if ($LASTEXITCODE) { throw 'Cargo metadata failed' }
    $versions = @($workspace.packages.version | Sort-Object -Unique)
    if ($versions.Count -ne 1 -or $versions[0] -notmatch '^\d+\.\d+\.\d+$') { throw 'Expected one workspace version X.Y.Z' }
    $version = $versions[0]
    if ($Tag -and $Tag -cne "v$version") { throw "Expected tag v$version, got $Tag" }
    if (!(Test-Path -LiteralPath $Compiler)) { $Compiler = (Get-Command ISCC.exe).Source }

    $installerDefines = @("/DReleaseVersion=$version")
    if (!$WithoutVad) {
        if (!$VadRoot) {
            $VadRoot = Join-Path $PSScriptRoot 'vendor/ASIOVADPRO-2.4.4.2-x64'
            ./fetch-vad.ps1 -Destination $VadRoot
        }
        $verifiedPackages = & ./check-vad-package.ps1 -Root $VadRoot -HashesOnly
        # Two driver versions, each with a 16x2 and a 4x8 package.
        if (@($verifiedPackages).Count -ne 4) { throw 'ASIOVADPRO 2016 and 2017 are required in both layouts' }
        $installerDefines += "/DLegacyVad=$VadRoot\2016"
        $installerDefines += "/DVad=$VadRoot"
    }

    cargo fmt --all -- --check
    if ($LASTEXITCODE) { throw 'Formatting failed' }
    & ./check-audio.ps1 -Profiles $profilePaths
    python -B tests/onset.py
    if ($LASTEXITCODE) { throw 'Detector tests failed' }
    python -B tests/onset.py --integration
    if ($LASTEXITCODE) { throw 'Offline FLAC capture failed' }

    # Pick a single x64 CRT version for both the installer and portable archive.
    $runtimeDll = Get-ChildItem 'C:\Program Files*\Microsoft Visual Studio\*\*\VC\Redist\MSVC\*\x64\Microsoft.VC*.CRT\vcruntime140.dll' |
        Sort-Object { [version]$_.VersionInfo.FileVersionRaw } -Descending | Select-Object -First 1
    if (!$runtimeDll) { throw 'MSVC x64 CRT redistributables missing' }
    $runtimeDir = New-Item -ItemType Directory -Force -Path 'target/package-runtime'
    $portableDir = New-Item -ItemType Directory -Force -Path 'target/portable'
    $packageDir = New-Item -ItemType Directory -Force -Path 'target/package'

    foreach ($dllName in 'vcruntime140.dll','vcruntime140_1.dll') {
        $runtimePath = Join-Path $runtimeDll.DirectoryName $dllName
        if ((Get-AuthenticodeSignature -LiteralPath $runtimePath).Status -ne 'Valid') { throw "Invalid signature: $runtimePath" }
        Copy-Item -LiteralPath $runtimePath -Destination $runtimeDir.FullName -Force
        Copy-Item -LiteralPath $runtimePath -Destination $portableDir.FullName -Force
    }
    Copy-Item 'target/native/release/asio-desktop.exe' "$portableDir/ASIO Link Pro X.exe" -Force
    Copy-Item 'target/native/release/asio_link_driver.dll','LICENSE','THIRD_PARTY.md','docs/windows-rs-LICENSE.txt' $portableDir.FullName -Force
    Copy-Item 'host/vendor/r8brain/License.txt' "$portableDir/r8brain-LICENSE.txt" -Force

    # Archive only these files. The staging directory can survive an earlier build.
    $portableFiles = @(
        'ASIO Link Pro X.exe'
        'asio_link_driver.dll'
        'vcruntime140.dll'
        'vcruntime140_1.dll'
        'LICENSE'
        'THIRD_PARTY.md'
        'windows-rs-LICENSE.txt'
        'r8brain-LICENSE.txt'
    )
    $archivePath = "$packageDir/ASIO-Link-Pro-X-x64.zip"
    Compress-Archive -LiteralPath ($portableFiles | ForEach-Object { Join-Path $portableDir.FullName $_ }) -DestinationPath $archivePath -Force

    & $Compiler /Q @installerDefines desktop/AsioLinkRust.iss
    if ($LASTEXITCODE) { throw 'Installer compilation failed' }
    $installerPath = "$packageDir/ASIO-Link-Pro-X-x64-Setup.exe"
    if (!$WithoutVad) {
        python -B tests/installer_vad.py $installerPath $VadRoot
        if ($LASTEXITCODE) { throw 'Incomplete ASIOVADPRO installer' }
    }
    # FileVersionRaw includes the Windows revision. Compare only major.minor.patch.
    foreach ($file in $installerPath,"$portableDir/ASIO Link Pro X.exe","$portableDir/asio_link_driver.dll") {
        $fileVersion = (Get-Item -LiteralPath $file).VersionInfo.FileVersionRaw.ToString(3)
        if ($fileVersion -ne $version) { throw "Unexpected version $fileVersion in $file" }
    }

    # The Linux release job consumes the two-space sha256sum format.
    $checksums = foreach ($file in $installerPath,$archivePath) {
        "$((Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash)  $(Split-Path $file -Leaf)"
    }
    $checksums | Set-Content -LiteralPath "$packageDir/SHA256SUMS.txt" -Encoding ascii
    $checksums
} finally {
    $env:CARGO_TARGET_DIR = $originalTargetDir
    Pop-Location
}
