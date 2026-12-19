#Requires -Version 7.2
[CmdletBinding()]
param([string]$Destination = "$PSScriptRoot\vendor\ASIOVADPRO-2.4.4.2-x64")
$ErrorActionPreference = 'Stop'
$revision = '365d8609c2e13308d30193d18f03df9da02dd7f8'
$source = "https://raw.githubusercontent.com/DirkoAudio/ASIOLinkProRepack/$revision/installer_payload/variants"
foreach ($layout in '16devices_2channels','4devices_8channels') {
    $dir = New-Item -ItemType Directory -Force -Path (Join-Path $Destination $layout)
    foreach ($ext in 'sys','cat','inf') {
        $file = "asiovadpro.$ext"
        $path = Join-Path $dir.FullName $file
        if (!(Test-Path -LiteralPath $path)) {
            Invoke-WebRequest -Uri "$source/$layout/x64/$file" -OutFile $path -MaximumRetryCount 2
        }
    }
}
& "$PSScriptRoot/check-vad-package.ps1" -Root $Destination -HashesOnly
