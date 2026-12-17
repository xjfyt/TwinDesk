# TwinDesk — Copyright (C) 2026 inukaasith. GPL-3.0, see LICENSE.
# Adapted from TwinDesk 3.3.5 windows-helper/build.cmd and windows/fullkvm/build.cmd.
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

function Build-Executable {
    param([string]$RelativePath, [string]$SourceDirectory, [string[]]$Options)

    $exe = Join-Path $work $RelativePath
    [void][IO.Directory]::CreateDirectory((Split-Path -Parent $exe))
    & $csc /nologo /optimize+ /platform:anycpu /target:exe /codepage:65001 "/out:$exe" @Options "$SourceDirectory\*.cs"
    if ($LASTEXITCODE -ne 0) { throw "csc.exe failed for $RelativePath ($LASTEXITCODE)." }
}

$target = Join-Path (Split-Path -Parent $PSScriptRoot) 'target'
$work = Join-Path $target "helper.$([guid]::NewGuid().ToString('N'))"
[void][IO.Directory]::CreateDirectory($work)
try {
    # Always use the pinned commit, including with a local Git source.
    $revision = '3f1671592f6dd94fff7ad9b9904aca481a447766'
    $origin = if ($SourceRoot) {
        (Resolve-Path -LiteralPath $SourceRoot).ProviderPath
    } else {
        'https://github.com/InukaAsith/TwinDesk.git'
    }
    $paths = @('/LICENSE', '/windows-helper/src/', '/windows/fullkvm/service/', '/windows/fullkvm/unlock/', '/windows/installer/icon.ico')
    $SourceRoot = Join-Path $work 'src'
    [void][IO.Directory]::CreateDirectory($SourceRoot)
    Invoke-SourceGit init -q
    Invoke-SourceGit remote add origin $origin
    Invoke-SourceGit fetch --depth=1 --no-tags --filter=blob:none origin $revision
    Invoke-SourceGit sparse-checkout set --no-cone @paths
    Invoke-SourceGit checkout -q --detach $revision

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

    $helper = 'helpers\macshare-winhelper.exe'
    Build-Executable $helper $src $references
    # Service.cs: Paths.AppRoot walks up three directories from the service's bin.
    $agent = 'windows-helper\bin\macshare-winhelper-agent.exe'
    $service = 'windows\fullkvm\bin\twindesk-fullkvm.exe'
    Build-Executable $agent $src ($references + '/define:MULTI;FULLKVM')
    # Adapt only the temporary checkout. The native setup dialog supplies the
    # account locally; never accept a password in the staged enrollment.
    $serviceSrc = Join-Path $SourceRoot 'windows\fullkvm\service'
    Copy-Item -LiteralPath "$PSScriptRoot\Enrollment.cs" -Destination $serviceSrc
    # Enrollment writes the key inventory, not the console configuration.
    # Invalidate pending approvals without tearing down the active input pipe.
    $manager = Join-Path $serviceSrc 'Service.cs'
    $source = [IO.File]::ReadAllText($manager)
    $marker = 'if (command == 128) { cfg = Config.Read();'
    if (!$source.Contains($marker)) { throw 'Unexpected Full KVM service commands.' }
    $source = $source.Replace($marker, 'if (command == 129) { if (unlock != null) unlock.ClientGone(); return; } ' + $marker)
    [IO.File]::WriteAllText($manager, $source)
    $unlock = Join-Path $serviceSrc 'Unlock.cs'
    $text = [IO.File]::ReadAllText($unlock)
    $edits = [ordered]@{
        'Win.Json.DeserializeObject(File.ReadAllText(stage)) as Dictionary<string, object>' = 'Enrollment.Read(stage)'
        'public long added = 0;' = 'public string peer = ""; public long added = 0;'
        'k["id"] = v.Value.id;' = 'k["peer"] = v.Value.peer; k["id"] = v.Value.id;'
        'nk.vault = UnlockCrypto.Seal' = 'nk.peer = Str(s, "peer"); nk.vault = UnlockCrypto.Seal'
        'sc.ExecuteCommand(128);' = 'sc.ExecuteCommand(129);'
        'open.Clear();' = 'open.Clear(); approved.Clear();'
    }
    foreach ($match in $edits.Keys) {
        if (-not $text.Contains($match)) { throw 'Unexpected Full KVM enrollment source.' }
        $text = $text.Replace($match, $edits[$match])
    }
    [IO.File]::WriteAllText($unlock, $text)
    Build-Executable $service $serviceSrc @(
        '/r:System.ServiceProcess.dll', '/r:System.Web.Extensions.dll', '/r:System.Core.dll', '/r:System.Security.dll'
    )
    $provider = 'windows\fullkvm\bin\TwinDeskUnlock.dll'
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    $vs = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    if (-not $vs) { throw 'Install Visual Studio with x64 C++ tools.' }
    $env:TD_VCVARS = Join-Path $vs 'VC\Auxiliary\Build\vcvars64.bat'
    Push-Location (Join-Path $SourceRoot 'windows\fullkvm\unlock')
    try {
        & cmd.exe /d /c 'call "%TD_VCVARS%" && cl /nologo /LD /O2 /EHsc /std:c++17 /W3 /DUNICODE /D_UNICODE TwinDeskUnlock.cpp /Fe:TwinDeskUnlock.dll /link /DEF:TwinDeskUnlock.def'
        if ($LASTEXITCODE -ne 0) { throw 'Cannot build the x64 credential provider.' }
        Move-Item -LiteralPath 'TwinDeskUnlock.dll' -Destination (Join-Path $work $provider)
    } finally {
        Pop-Location
        Remove-Item Env:TD_VCVARS
    }
    $icon = 'helpers\TwinDesk.ico'
    Copy-Item -LiteralPath "$SourceRoot\windows\installer\icon.ico" -Destination (Join-Path $work $icon)
    $artifacts = @($helper, $agent, $service, $provider, $icon)

    # Publish only after every requested executable has compiled.
    foreach ($artifact in $artifacts) {
        $destination = Join-Path $target $artifact
        [void][IO.Directory]::CreateDirectory((Split-Path -Parent $destination))
        Move-Item -LiteralPath (Join-Path $work $artifact) -Destination $destination -Force
        Write-Host "Built $destination (SDK $SdkVersion)"
    }
} finally {
    Remove-Item -LiteralPath $work -Recurse -Force
}
