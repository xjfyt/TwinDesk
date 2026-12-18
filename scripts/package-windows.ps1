#Requires -Version 5.1
[CmdletBinding()]
param(
    [string]$SourceRoot,
    [string]$Iscc,
    [ValidateSet('x64', 'arm64')][string]$Arch
)

$ErrorActionPreference = 'Stop'
if (!$Iscc -and $env:OS -eq 'Windows_NT') {
    $Iscc = @("${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe", "$env:ProgramFiles\Inno Setup 6\ISCC.exe") |
        Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } |
        Select-Object -First 1
}
if ($env:OS -ne 'Windows_NT' -or !$Iscc -or -not (Test-Path -LiteralPath $Iscc -PathType Leaf)) {
    throw 'Build on Windows with Inno Setup 6.3 or newer. Pass -Iscc for a custom compiler location.'
}
$compiler = (Resolve-Path -LiteralPath $Iscc).ProviderPath
. "$PSScriptRoot\windows-tools.ps1"
$tools = if ($Arch) { Get-WindowsTools -Arch $Arch } else { Get-WindowsTools }
$target = $tools.Target
$options = @{ Arch = $tools.Arch; SdkVersion = $tools.SdkVersion }
if ($SourceRoot) { $options.SourceRoot = (Resolve-Path -LiteralPath $SourceRoot).ProviderPath }
$previousFxc = $env:GPUI_FXC_PATH
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    $env:GPUI_FXC_PATH = $tools.Fxc
    $metadata = & cargo metadata --locked --no-deps --format-version 1
    if ($LASTEXITCODE -ne 0) { throw 'Cannot read workspace metadata.' }
    $version = (($metadata | ConvertFrom-Json).packages | Where-Object name -eq 'twindesk-desktop').version
    if ($null -ne $env:TWINDESK_BUILD_VERSION) { $version = $env:TWINDESK_BUILD_VERSION }
    if ($version -cnotmatch '^\d+\.\d+\.\d+(-beta\.[1-9]\d*)?\z') { throw 'Invalid desktop version.' }
    # Reserve the highest revision for the release following this beta series.
    $numeric = if ($version.Contains('-beta.')) { $version -replace '-beta\.', '.' } else { "$version.65535" }
    $driver = Join-Path $PWD "crates\display-setup\mttvdd\$($tools.Arch)"
    Assert-NativeMachine "$driver\MttVDD.dll" $tools.Arch
    $signTool = Join-Path (Split-Path -Parent $tools.Fxc) 'signtool.exe'
    foreach ($file in @('MttVDD.inf', 'MttVDD.dll')) {
        & $signTool verify /pa /c "$driver\mttvdd.cat" "$driver\$file"
        if ($LASTEXITCODE -ne 0) { throw "Invalid MttVDD catalog or payload: $file" }
    }
    & cargo build --locked --release --target $target --target-dir target -p twindesk-desktop -p twindesk-display
    if ($LASTEXITCODE -ne 0) { throw 'Desktop build failed.' }
    Assert-NativeMachine "$PWD\target\$target\release\twindesk-desktop.exe" $tools.Arch
    Assert-NativeMachine "$PWD\target\$target\release\twindesk-display.exe" $tools.Arch
    & "$PSScriptRoot\build-helper.ps1" @options
    $desktopHash = (Get-FileHash -LiteralPath "$PWD\target\$target\release\twindesk-desktop.exe" -Algorithm SHA256).Hash
    $upgradeTool = Join-Path $PWD 'target\UpgradeServices.exe'
    & "$env:WINDIR\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /optimize+ /platform:anycpu /target:exe /codepage:65001 "/out:$upgradeTool" /r:System.ServiceProcess.dll "$PSScriptRoot\UpgradeServices.cs"
    if ($LASTEXITCODE -ne 0) { throw 'Cannot build the installer service controller.' }
    $upgradeHash = (Get-FileHash -LiteralPath $upgradeTool -Algorithm SHA256).Hash
    $defaults = Join-Path (Split-Path -Parent $compiler) 'Default.isl'
    & "$PSScriptRoot\inno\prepare.ps1" -DefaultFile $defaults -Destination "$PWD\target\ChineseSimplified.isl"
    & $compiler "/DUpgradeToolHash=$upgradeHash" "/DDesktopHash=$desktopHash" "/DDesktopVersion=$version" "/DNumericVersion=$numeric" "/DDesktopArch=$($tools.Arch)" "/DRustTarget=$target" "$PSScriptRoot\windows.iss"
    if ($LASTEXITCODE -ne 0) { throw 'Inno Setup failed.' }
} finally {
    $env:GPUI_FXC_PATH = $previousFxc
    Pop-Location
}
