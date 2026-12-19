# Read-only audit of DirkoAudio/ASIOLinkProRepack 365d8609c2e13308d30193d18f03df9da02dd7f8.
[CmdletBinding()]
param([switch]$HashesOnly,[string]$Root = "$PSScriptRoot\vendor\ASIOVADPRO-2.4.4.2-x64")
$ErrorActionPreference='Stop'
if (!$HashesOnly) {
$kits=Join-Path ([Environment]::GetFolderPath('ProgramFilesX86')) 'Windows Kits\10\bin'
$tool=Get-ChildItem "$kits\*\x64\signtool.exe" | Sort-Object FullName -Descending | Select-Object -First 1
if (!$tool) {throw 'SignTool not found'}
}
$layouts = @{
    '16devices_2channels'='6cff6cd5dd0ae80936a5606ae0870700c6e90aba1d0acd550004dedc62f39d9d'
    '4devices_8channels'='b7b467879f7a212275bb7ef455aed9181a4c81eef7216e819a5687340367ebc9'
}
foreach ($layout in $layouts.Keys) {
    $dir=Join-Path $Root $layout
    $expected=@{
        inf=$layouts[$layout]
        cat='9209f361c647e8db2aff91a08a5f5dcaef6c71dd10d1c3d94168f46dffe91512'
        sys='ea438781557df6f74d12a7db1d53108d9631995cdda0c669c40e8051ced1dd27'
    }
    foreach ($ext in $expected.Keys) {
        $path=Join-Path $dir "asiovadpro.$ext"
        if ((Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -ne $expected[$ext]) {
            throw "Hash mismatch: $path"
        }
    }
    if ($HashesOnly) { [pscustomobject]@{Layout=$layout; SHA256=$true}; continue }
    $cat=Join-Path $dir 'asiovadpro.cat'
    $kernel=$true
    foreach ($ext in 'sys','inf') {
        $path=Join-Path $dir "asiovadpro.$ext"
        & $tool.FullName verify /q /pa /c $cat $path
        if ($LASTEXITCODE) {throw "Catalog verification failed: $path"}
        & $tool.FullName verify /q /kp /c $cat $path
        if ($LASTEXITCODE) {$kernel=$false}
    }
    [pscustomobject]@{Layout=$layout; SHA256=$true; Authenticode=$true; KernelPolicy=$kernel}
}
