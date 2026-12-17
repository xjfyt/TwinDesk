#Requires -Version 5.1
[CmdletBinding()]
param(
    [string]$SourceRoot,
    [string]$Iscc = "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe"
)

$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT' -or -not (Test-Path -LiteralPath $Iscc -PathType Leaf)) {
    throw 'Build on Windows with Inno Setup 6.3 or newer. Pass -Iscc for a custom compiler location.'
}
$compiler = (Resolve-Path -LiteralPath $Iscc).ProviderPath
$options = @{}
if ($SourceRoot) { $options.SourceRoot = (Resolve-Path -LiteralPath $SourceRoot).ProviderPath }
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    $metadata = & cargo metadata --locked --no-deps --format-version 1
    if ($LASTEXITCODE -ne 0) { throw 'Cannot read workspace metadata.' }
    $version = (($metadata | ConvertFrom-Json).packages | Where-Object name -eq 'twindesk-desktop').version
    if ($null -ne $env:TWINDESK_BUILD_VERSION) { $version = $env:TWINDESK_BUILD_VERSION }
    if ($version -cnotmatch '^\d+\.\d+\.\d+(-beta\.[1-9]\d*)?\z') { throw 'Invalid desktop version.' }
    $numeric = $version -replace '-beta\.', '.'
    & cargo build --locked --release --target x86_64-pc-windows-msvc --target-dir target -p twindesk-desktop
    if ($LASTEXITCODE -ne 0) { throw 'Desktop build failed.' }
    & "$PSScriptRoot\build-helper.ps1" @options
    & $compiler "/DDesktopVersion=$version" "/DNumericVersion=$numeric" "$PSScriptRoot\windows.iss"
    if ($LASTEXITCODE -ne 0) { throw 'Inno Setup failed.' }
} finally {
    Pop-Location
}
