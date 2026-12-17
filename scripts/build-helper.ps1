# TwinDesk — Copyright (C) 2026 inukaasith. GPL-3.0, see LICENSE.
# Adapted from TwinDesk 3.3.5 windows-helper/build.cmd for the single-device JSONL helper.
#Requires -Version 5.1
[CmdletBinding()]
param(
    [ValidateNotNullOrEmpty()][string]$SourceRoot,
    [ValidatePattern('^10\.\d+\.\d+\.\d+$')][string]$SdkVersion
)

$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT') {
    throw 'Run this script on Windows with .NET Framework and the Windows 10/11 SDK.'
}

$framework = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319'
$csc = Join-Path $framework 'csc.exe'
if (-not (Test-Path -LiteralPath $csc -PathType Leaf)) {
    throw "Missing .NET Framework C# compiler: $csc"
}

# WinRT requires the unified Windows.winmd, not the split System32 metadata.
$metadata = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\UnionMetadata'
if (-not $SdkVersion -and (Test-Path -LiteralPath $metadata)) {
    $SdkVersion = Get-ChildItem -LiteralPath $metadata -Directory |
        Where-Object {
            $_.Name -match '^10\.\d+\.\d+\.\d+$' -and
            (Test-Path -LiteralPath (Join-Path $_.FullName 'Windows.winmd') -PathType Leaf)
        } |
        Sort-Object { [version]$_.Name } -Descending |
        Select-Object -First 1 -ExpandProperty Name
}
$winmd = Join-Path $metadata "$SdkVersion\Windows.winmd"
if (-not $SdkVersion -or -not (Test-Path -LiteralPath $winmd -PathType Leaf)) {
    throw "Install the Windows 10/11 SDK with Windows.winmd under $metadata or check -SdkVersion."
}

function Invoke-SourceGit {
    & git -C $SourceRoot @args
    if ($LASTEXITCODE -ne 0) { throw "git $($args[0]) failed ($LASTEXITCODE)." }
}

$target = Join-Path (Split-Path -Parent $PSScriptRoot) 'target'
$out = Join-Path $target 'helpers'
$work = Join-Path $target "helper.$([guid]::NewGuid().ToString('N'))"
[void][IO.Directory]::CreateDirectory($out)
[void][IO.Directory]::CreateDirectory($work)
try {
    if (-not $SourceRoot) {
        $revision = '3f1671592f6dd94fff7ad9b9904aca481a447766'
        $SourceRoot = Join-Path $work 'src'
        [void][IO.Directory]::CreateDirectory($SourceRoot)
        Invoke-SourceGit init -q
        Invoke-SourceGit remote add origin https://github.com/InukaAsith/TwinDesk.git
        Invoke-SourceGit fetch --depth=1 --no-tags --filter=blob:none origin $revision
        Invoke-SourceGit sparse-checkout set --no-cone '/LICENSE' '/windows-helper/src/'
        Invoke-SourceGit checkout -q --detach $revision
    }

    $src = Join-Path $SourceRoot 'windows-helper\src'
    if (-not (Test-Path -LiteralPath (Join-Path $src 'Program.cs') -PathType Leaf)) {
        throw "Missing $src\Program.cs. Pass the TwinDesk 3.3.5 repository root to -SourceRoot."
    }
    $references = @(
        'System.Web.Extensions.dll', 'System.Management.dll', 'System.Windows.Forms.dll',
        'System.Drawing.dll', 'System.Security.dll',
        "$framework\WPF\UIAutomationClient.dll", "$framework\WPF\UIAutomationTypes.dll",
        "$framework\WPF\WindowsBase.dll", $winmd,
        "$framework\System.Runtime.WindowsRuntime.dll", "$framework\System.Runtime.dll",
        "$framework\System.Threading.Tasks.dll", "$framework\System.Runtime.InteropServices.WindowsRuntime.dll"
    ) | ForEach-Object { "/r:$_" }

    $exe = Join-Path $work 'macshare-winhelper.exe'
    & $csc /nologo /optimize+ /platform:anycpu /target:exe /codepage:65001 "/out:$exe" @references "$src\*.cs"
    if ($LASTEXITCODE -ne 0) { throw "csc.exe failed ($LASTEXITCODE)." }
    $destination = Join-Path $out 'macshare-winhelper.exe'
    Move-Item -LiteralPath $exe -Destination $destination -Force
    Write-Host "Built $destination (AnyCPU, SDK $SdkVersion)"
} finally {
    Remove-Item -LiteralPath $work -Recurse -Force
}
