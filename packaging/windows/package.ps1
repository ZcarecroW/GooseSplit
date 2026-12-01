<#
.SYNOPSIS
  Builds GooseSplit's release artifacts into dist\: the portable zip, the MSI (when the WiX
  Toolset v5 is installed) and SHA256SUMS.txt.

.DESCRIPTION
  Run from anywhere:  packaging\windows\package.ps1 [-SkipBuild]

  The artifacts are not code-signed. Windows SmartScreen warns about unsigned downloads; the
  release notes must say so. Install WiX with:  dotnet tool install --global wix --version 5.0.2
  The installer's progress, error and finish pages come from WiX's UI extension, which this
  script adds to WiX's global extension cache (from NuGet) the first time.
#>
param(
    # Use the release binaries that are already in target\release.
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
Set-Location $root

# The one place the version lives is the workspace manifest.
$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"$' | Select-Object -First 1).Matches[0].Groups[1].Value
if (-not $version) { throw 'No version found in Cargo.toml.' }
$name = "goosesplit-$version-windows-x64"

if (-not $SkipBuild) {
    cargo build --release --locked -p goosesplit -p goosesplit-cli -p goosesplit-probe
    if ($LASTEXITCODE -ne 0) { throw 'The release build failed.' }
}

$release = Join-Path $root 'target\release'
$dist = Join-Path $root 'dist'
$stage = Join-Path $dist $name
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Force (Join-Path $stage 'driver') | Out-Null

# The window program must be a GUI program (no console flashes up), the other two console programs.
function Get-Subsystem([string]$exe) {
    $bytes = [IO.File]::ReadAllBytes($exe)
    $pe = [BitConverter]::ToInt32($bytes, 0x3C)
    [BitConverter]::ToUInt16($bytes, $pe + 0x5C)
}
$expected = @{ 'goosesplit.exe' = 2; 'goosesplit-cli.exe' = 3; 'goosesplit-probe.exe' = 3 }
foreach ($exe in $expected.Keys) {
    $path = Join-Path $release $exe
    if (-not (Test-Path $path)) { throw "$exe is missing from target\release." }
    $subsystem = Get-Subsystem $path
    if ($subsystem -ne $expected[$exe]) { throw "$exe has PE subsystem $subsystem, expected $($expected[$exe])." }
    Copy-Item $path $stage
}

# The driver must be the exact file the app is built to accept.
$pinned = (Select-String -Path crates\splitdrv\src\service.rs -Pattern 'DRIVER_SHA256: &str = "([0-9a-f]{64})"').Matches[0].Groups[1].Value
$actual = (Get-FileHash driver\x64\mullvad-split-tunnel.sys -Algorithm SHA256).Hash.ToLower()
if ($actual -ne $pinned) { throw "driver\x64\mullvad-split-tunnel.sys does not match the checksum pinned in service.rs." }
Copy-Item driver\x64\mullvad-split-tunnel.sys, driver\x64\mullvad-split-tunnel.cat, driver\x64\mullvad-split-tunnel.inf (Join-Path $stage 'driver')
Copy-Item driver\README.md, driver\LICENSE-GPL.md, driver\LICENSE-MPL.txt (Join-Path $stage 'driver')
Copy-Item README.md, LICENSE, ATTRIBUTION.md $stage
Copy-Item assets\app-icon\goosesplit.ico $stage

$artifacts = @()

$zip = Join-Path $dist "$name-portable.zip"
if (Test-Path $zip) { Remove-Item $zip -Force }
# The icon file is only needed to build the installer.
Compress-Archive -Path (Get-ChildItem $stage -Exclude 'goosesplit.ico') -DestinationPath $zip
$artifacts += $zip

$wix = Get-Command wix -ErrorAction SilentlyContinue
if ($wix) {
    $msi = Join-Path $dist "$name.msi"
    if (Test-Path $msi) { Remove-Item $msi -Force }
    # The version of the UI extension must match WiX's own.
    $ui = 'WixToolset.UI.wixext/5.0.2'
    if (-not ((& $wix.Source extension list -g) -match [regex]::Escape($ui.Replace('/', ' ')))) {
        & $wix.Source extension add -g $ui
        if ($LASTEXITCODE -ne 0) { throw "WiX's UI extension could not be added." }
    }
    & $wix.Source build packaging\windows\goosesplit.wxs -arch x64 -ext $ui -d "Version=$version" -d "Stage=$stage" -o $msi
    if ($LASTEXITCODE -ne 0) { throw 'The installer build failed.' }
    Remove-Item (Join-Path $dist "$name.wixpdb") -ErrorAction SilentlyContinue
    $artifacts += $msi
} else {
    Write-Warning 'The WiX Toolset is not installed: no MSI was built. dotnet tool install --global wix --version 5.0.2'
}

$sums = Join-Path $dist 'SHA256SUMS.txt'
$artifacts | ForEach-Object { '{0}  {1}' -f (Get-FileHash $_ -Algorithm SHA256).Hash.ToLower(), (Split-Path $_ -Leaf) } | Set-Content -Path $sums -Encoding ascii
$artifacts += $sums

Write-Warning 'The artifacts are not code-signed. Windows SmartScreen will warn on first start.'
$artifacts | ForEach-Object { Get-Item $_ | Select-Object Name, Length }
