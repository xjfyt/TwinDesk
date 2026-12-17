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
$options = @{ Professional = $true }
if ($SourceRoot) { $options.SourceRoot = (Resolve-Path -LiteralPath $SourceRoot).ProviderPath }
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    $metadata = & cargo metadata --locked --no-deps --format-version 1
    if ($LASTEXITCODE -ne 0) { throw 'Cannot read workspace metadata.' }
    $version = (($metadata | ConvertFrom-Json).packages | Where-Object name -eq 'twindesk-desktop').version
    if ($version -notmatch '^\d+\.\d+\.\d+$') { throw 'Expected a numeric desktop version.' }
    & cargo build --locked --release --target x86_64-pc-windows-msvc --target-dir target -p twindesk-desktop
    if ($LASTEXITCODE -ne 0) { throw 'Desktop build failed.' }
    & "$PSScriptRoot\build-helper.ps1" @options
    & $compiler "/DDesktopVersion=$version" "$PSScriptRoot\professional.iss"
    if ($LASTEXITCODE -ne 0) { throw 'Inno Setup failed.' }
} finally {
    Pop-Location
}
