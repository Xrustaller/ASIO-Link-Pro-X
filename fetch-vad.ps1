#Requires -Version 7.2
[CmdletBinding()]
param([string]$Destination = "$PSScriptRoot\vendor\ASIOVADPRO-2.4.4.2-x64")
$ErrorActionPreference = 'Stop'

# Keep this revision in sync with the pinned SHA-256 values in check-vad-package.ps1.
$revision = '365d8609c2e13308d30193d18f03df9da02dd7f8'
$variantSource = "https://raw.githubusercontent.com/DirkoAudio/ASIOLinkProRepack/$revision/installer_payload/variants"

# Reuse existing downloads. Verify all files together, including cached copies.
foreach ($layout in '16devices_2channels', '4devices_8channels') {
    $layoutDir = New-Item -ItemType Directory -Force -Path (Join-Path $Destination $layout)
    foreach ($extension in 'sys', 'cat', 'inf') {
        $fileName = "asiovadpro.$extension"
        $destinationPath = Join-Path $layoutDir.FullName $fileName
        if (!(Test-Path -LiteralPath $destinationPath)) {
            Invoke-WebRequest -Uri "$variantSource/$layout/x64/$fileName" -OutFile $destinationPath -MaximumRetryCount 2
        }
    }
}

$legacyDir = New-Item -ItemType Directory -Force -Path (Join-Path $Destination '2016')
foreach ($extension in 'sys', 'cat', 'inf') {
    $fileName = "asiovadpro.$extension"
    $destinationPath = Join-Path $legacyDir.FullName $fileName
    if (!(Test-Path -LiteralPath $destinationPath)) {
        Invoke-WebRequest -Uri "https://raw.githubusercontent.com/DirkoAudio/ASIOLinkProRepack/$revision/original_extracted/x64/$fileName" -OutFile $destinationPath -MaximumRetryCount 2
    }
}

# Restore the byte-exact catalogued 2016 stereo INF. The upstream x64
# directory only includes the 4x8 INF. Both hashes are checked below.
$legacyStereoInf = Join-Path $legacyDir.FullName 'stereo.inf'
if (!(Test-Path -LiteralPath $legacyStereoInf)) {
    $stereoInf2017 = (Resolve-Path -LiteralPath (Join-Path $Destination '16devices_2channels/asiovadpro.inf')).Path
    # Latin1 preserves each original byte, including the line endings.
    $infText = [IO.File]::ReadAllText($stereoInf2017, [Text.Encoding]::Latin1)
    $legacyText = $infText.Replace('02/16/2017,13.37.53.806', '07/31/2016,9.28.18.236')
    [IO.File]::WriteAllText($legacyStereoInf, $legacyText, [Text.Encoding]::Latin1)
}
& "$PSScriptRoot/check-vad-package.ps1" -Root $Destination -HashesOnly
