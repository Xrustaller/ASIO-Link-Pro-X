# Read-only audit of DirkoAudio/ASIOLinkProRepack 365d8609c2e13308d30193d18f03df9da02dd7f8.
[CmdletBinding()]
param(
    [switch]$HashesOnly,
    [string]$Root = "$PSScriptRoot\vendor\ASIOVADPRO-2.4.4.2-x64"
)
$ErrorActionPreference = 'Stop'

if (!$HashesOnly) {
    $sdkBin = Join-Path ([Environment]::GetFolderPath('ProgramFilesX86')) 'Windows Kits\10\bin'
    $signTool = Get-ChildItem "$sdkBin\*\x64\signtool.exe" |
        Sort-Object FullName -Descending |
        Select-Object -First 1
    if (!$signTool) { throw 'SignTool not found' }
}

# The two layouts use different INF files but share the SYS and CAT for each year.
$infHashes2017 = @{
    '16devices_2channels' = '6cff6cd5dd0ae80936a5606ae0870700c6e90aba1d0acd550004dedc62f39d9d'
    '4devices_8channels' = 'b7b467879f7a212275bb7ef455aed9181a4c81eef7216e819a5687340367ebc9'
}
$infHashes2016 = @{
    '16devices_2channels' = 'eecdf254ea5c2e421141c593224f24193c7f9f32368d7016e1b3af757095a645'
    '4devices_8channels' = '5bf41ae7c797fc8e6b6712ed5d4f3f2956cddb5daad2ba756cc7e1ed5573d321'
}

foreach ($year in 2017, 2016) {
    if ($year -eq 2016 -and !(Test-Path -LiteralPath (Join-Path $Root '2016'))) { continue }
    foreach ($layout in $infHashes2017.Keys) {
        $packageDir = Join-Path $Root $layout
        $expectedHashes = @{
            inf = $infHashes2017[$layout]
            cat = '9209f361c647e8db2aff91a08a5f5dcaef6c71dd10d1c3d94168f46dffe91512'
            sys = 'ea438781557df6f74d12a7db1d53108d9631995cdda0c669c40e8051ced1dd27'
        }
        $infName = 'asiovadpro.inf'
        if ($year -eq 2016) {
            $packageDir = Join-Path $Root '2016'
            if ($layout -eq '16devices_2channels') { $infName = 'stereo.inf' }
            $expectedHashes = @{
                inf = $infHashes2016[$layout]
                cat = 'ca0c315ab7f1f763958c3a6df75866da6d5bbf71e23e0f62449cacdd9b5ef889'
                sys = '622517c9811f514ac12462d568ae21dcb3233bd62b0a0d48f74e47df8732c503'
            }
        }
        foreach ($extension in $expectedHashes.Keys) {
            $path = Join-Path $packageDir "asiovadpro.$extension"
            if ($extension -eq "inf") { $path = Join-Path $packageDir $infName }
            if ((Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -ne $expectedHashes[$extension]) {
                throw "Hash mismatch: $path"
            }
        }
        if ($HashesOnly) {
            [pscustomobject]@{ Year = $year; Layout = $layout; SHA256 = $true }
            continue
        }

        # A failed Authenticode check aborts the audit. Report kernel policy
        # separately because the two Windows verification policies can disagree.
        $catalogPath = Join-Path $packageDir 'asiovadpro.cat'
        $passesKernelPolicy = $true
        foreach ($extension in 'sys', 'inf') {
            $path = Join-Path $packageDir "asiovadpro.$extension"
            if ($extension -eq "inf") { $path = Join-Path $packageDir $infName }
            & $signTool.FullName verify /q /pa /c $catalogPath $path
            if ($LASTEXITCODE) { throw "Catalog verification failed: $path" }
            & $signTool.FullName verify /q /kp /c $catalogPath $path
            if ($LASTEXITCODE) { $passesKernelPolicy = $false }
        }
        [pscustomobject]@{
            Year = $year
            Layout = $layout
            SHA256 = $true
            Authenticode = $true
            KernelPolicy = $passesKernelPolicy
        }
    }
}
