# TwinDesk — Copyright (C) 2026 inukaasith. GPL-3.0, see LICENSE.
# Adapted from TwinDesk 3.3.5 windows-helper/build.cmd and windows/fullkvm/build.cmd.
#Requires -Version 5.1
[CmdletBinding()]
param(
    [ValidateNotNullOrEmpty()][string]$SourceRoot,
    [ValidatePattern('^10\.\d+\.\d+\.\d+$')][string]$SdkVersion,
    [ValidateSet('x64', 'arm64')][string]$Arch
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

. "$PSScriptRoot\windows-tools.ps1"
$toolOptions = @{}
if ($Arch) { $toolOptions.Arch = $Arch }
if ($SdkVersion) { $toolOptions.SdkVersion = $SdkVersion }
$tools = Get-WindowsTools @toolOptions
$winmd = $tools.Winmd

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

function Test-Keyboard {
    # Exercise the real hook and injector without installing hooks or sending
    # input to the build machine. Only the test copy has stubbed Win32 calls.
    $testSrc = Join-Path $work 'keyboard-tests'
    Copy-Item -LiteralPath $src -Destination $testSrc -Recurse
    $edits = @(
        @('Capture.cs', 'Native.CallNextHookEx(', 'KeyboardStub.CallNextHookEx('),
        @('Inject.cs', 'Native.SendInput(', 'KeyboardStub.SendInput('),
        @('Capture.cs', 'Environment.TickCount', 'KeyboardStub.TickCount'),
        @('CaptureMulti.cs', 'Environment.TickCount', 'KeyboardStub.TickCount')
    )
    foreach ($edit in $edits) {
        $file, $match, $replacement = $edit
        $path = Join-Path $testSrc $file
        $text = [IO.File]::ReadAllText($path)
        if (!$text.Contains($match)) { throw "Missing $match in $file." }
        [IO.File]::WriteAllText($path, $text.Replace($match, $replacement))
    }
    $options = $references + @('/main:MacShare.Capture', "$PSScriptRoot\WindowsKeyboardTests.cs")
    foreach ($mode in @('desktop', 'agent')) {
        if ($mode -eq 'agent') { $options += '/define:MULTI;FULLKVM' }
        $name = "keyboard-$mode.exe"
        Build-Executable $name $testSrc $options
        & (Join-Path $work $name)
        if ($LASTEXITCODE -ne 0) { throw "Windows keyboard tests failed ($mode)." }
    }
}

$repo = Split-Path -Parent $PSScriptRoot
$target = Join-Path $repo 'target'
$work = Join-Path $target "helper.$([guid]::NewGuid().ToString('N'))"
[void][IO.Directory]::CreateDirectory($work)
try {
    # Always use the pinned commit, including with a local Git source.
    $revision = '3f1671592f6dd94fff7ad9b9904aca481a447766'
    $paths = @('/LICENSE', '/windows-helper/src/', '/windows-helper/pad/', '/windows/fullkvm/service/', '/windows/fullkvm/unlock/')
    $localSource = if ($SourceRoot) { (Resolve-Path -LiteralPath $SourceRoot).ProviderPath }
    $SourceRoot = Join-Path $work 'src'
    [void][IO.Directory]::CreateDirectory($SourceRoot)
    Invoke-SourceGit init -q
    if ($localSource) {
        # Borrow objects without fetching from a partial clone. A local fetch
        # can itself ask for missing, unrelated objects and recurse. Only the
        # temporary repo has an index to update, and it has no remote.
        $objects = & git -C $localSource rev-parse --git-path objects
        if ($LASTEXITCODE -ne 0 -or !$objects) { throw "Invalid local Git source: $localSource" }
        if (![IO.Path]::IsPathRooted($objects)) { $objects = Join-Path $localSource $objects }
        $objects = (Resolve-Path -LiteralPath $objects).ProviderPath.Replace('\', '/')
        $alternates = Join-Path $SourceRoot '.git\objects\info\alternates'
        [IO.File]::WriteAllText($alternates, $objects + [char]10, [Text.UTF8Encoding]::new($false))
        $wanted = $paths | ForEach-Object { $_.TrimStart('/') }
        Invoke-SourceGit restore "--source=$revision" --staged --worktree -- @wanted
    } else {
        Invoke-SourceGit remote add origin 'https://github.com/InukaAsith/TwinDesk.git'
        Invoke-SourceGit fetch --depth=1 --no-tags --filter=blob:none origin $revision
        Invoke-SourceGit sparse-checkout set --no-cone @paths
        Invoke-SourceGit checkout -q --detach $revision
    }
    Invoke-SourceGit apply --whitespace=error "$PSScriptRoot\windows-keyboard.patch"
    Invoke-SourceGit apply --whitespace=error "$PSScriptRoot\windows-device.patch"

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

    # Both desktop and service agents use these temporary sources. Keep the
    # lock-screen correction, but don't warp an already correctly landed drag.
    $inject = Join-Path $src 'Inject.cs'
    $source = [IO.File]::ReadAllText($inject)
    $marker = 'Native.SetCursorPos(x, y);'
    if (!$source.Contains($marker)) { throw 'Unexpected cursor positioning code.' }
    $correction = @'
Native.POINT landed;
            if (!Native.GetCursorPos(out landed) || landed.x != x || landed.y != y)
                Native.SetCursorPos(x, y);
'@
    $source = $source.Replace($marker, $correction)
    [IO.File]::WriteAllText($inject, $source)

    # Walk and edge detection run for every move. Read the current display
    # list directly, without allocating a fresh Rectangle[] per lookup.
    $screens = Join-Path $src 'Screens.cs'
    $source = [IO.File]::ReadAllText($screens)
    $edits = [ordered]@{
        'foreach (Rectangle r in All()) if (r.Contains(x, y)) { mon = r; return true; }' =
            'foreach (Screen screen in Screen.AllScreens) { Rectangle r = screen.Bounds; if (r.Contains(x, y)) { mon = r; return true; } }'
        'foreach (Rectangle r in All()) if (r.Contains(x, y)) return true;' =
            'foreach (Screen screen in Screen.AllScreens) if (screen.Bounds.Contains(x, y)) return true;'
    }
    foreach ($marker in $edits.Keys) {
        if (!$source.Contains($marker)) { throw 'Unexpected screen lookup code.' }
        $source = $source.Replace($marker, $edits[$marker])
    }
    [IO.File]::WriteAllText($screens, $source)

    # FeedReturn runs synchronously after injection. At zero resistance it
    # can beat Explorer's DragEnter and return without DropEdge's file list.
    # Allow two 50 ms strip timer ticks plus dispatch time for a held left
    # button only. Neither ordinary motion nor a release waits for a timer.
    $returns = @(
        @('Capture.cs', 'if (retPush < retResistance || !Dwelt(retResistance, retSince, now)) return;', 'retSince', 'return'),
        @('CaptureMulti.cs', 'if (e.Amount < retResistance || !Dwelt(retResistance, e.Since, now)) continue;', 'e.Since', 'continue')
    )
    foreach ($edit in $returns) {
        $file, $marker, $since, $action = $edit
        $capture = Join-Path $src $file
        $source = [IO.File]::ReadAllText($capture)
        if ($source.IndexOf($marker) -lt 0 -or $source.IndexOf($marker) -ne $source.LastIndexOf($marker)) {
            throw "Unexpected file drag return code in $file."
        }
        $guard = "if (DragFiles && (now - $since).TotalMilliseconds < 125 && (Native.GetAsyncKeyState(0x01) & 0x8000) != 0) $action;"
        [IO.File]::WriteAllText($capture, $source.Replace($marker, "$guard`r`n                $marker"))
    }

    Test-Keyboard
    $helper = 'helpers\macshare-winhelper.exe'
    Build-Executable $helper $src $references
    # Media has no command dispatcher or privileged entry point. Reuse only
    # the pinned process-loopback implementation and its settings reader.
    $media = 'helpers\TwinDesk-media.exe'
    $mediaSrc = Join-Path $work 'media'
    [void][IO.Directory]::CreateDirectory($mediaSrc)
    Copy-Item -LiteralPath "$PSScriptRoot\Media.cs", "$src\SoundCapture.cs", "$src\Json.cs" -Destination $mediaSrc
    Build-Executable $media $mediaSrc $references
    # Service.cs: Paths.AppRoot walks up three directories from the service's bin.
    $agent = 'windows-helper\bin\macshare-winhelper-agent.exe'
    $service = 'windows\fullkvm\bin\twindesk-fullkvm.exe'
    # The pinned service merges its agent's stderr into the JSON stdout
    # stream. HideCursor logs before "edge", breaking the first crossing.
    # Silence stderr only for --agent, after .NET sets the console encoding.
    $agentMain = Join-Path $src 'Program.cs'
    $source = [IO.File]::ReadAllText($agentMain)
    $marker = 'Console.OutputEncoding = new UTF8Encoding(false);'
    if (!$source.Contains($marker)) { throw 'Unexpected Full KVM agent console setup.' }
    $source = $source.Replace($marker, $marker + ' if (Agent.On) Console.SetError(System.IO.TextWriter.Null);')
    [IO.File]::WriteAllText($agentMain, $source)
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
    # A UAC desktop switch replaces the agent. Keep the latest state and
    # writes atomic with replay, so a late replay cannot re-arm capture.
    $remember = 'if (Array.IndexOf(Replayed, cmd) >= 0) kept[cmd] = clean;'
    $send = 'lock (agentGate) { if (agent != null) agent.Write(clean); }'
    $replay = 'if (readySent) { Replay(a); continue; }'
    foreach ($marker in @($remember, $send, $replay)) {
        if (!$source.Contains($marker)) { throw 'Unexpected Full KVM agent handoff.' }
    }
    $source = $source.Replace($remember, '').Replace($send,
        "lock (agentGate) { $remember if (agent != null) agent.Write(clean); }")
    $source = $source.Replace($replay,
        'if (readySent) { lock (agentGate) { if (!done && agent == a) Replay(a); } continue; }')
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
    $pad = 'helpers\twindesk-pad.exe'
    $padLicense = 'helpers\ViGEmClient-LICENSE.txt'
    $padSrc = Join-Path $SourceRoot 'windows-helper\pad'
    Copy-Item -LiteralPath "$padSrc\vigem\LICENSE" -Destination (Join-Path $work $padLicense)
    # Signal readiness only after ViGEmBus creates the local virtual device.
    # Build the client from the pinned sources. Never fetch or install a driver.
    $padCpp = Join-Path $padSrc 'pad.cpp'
    $source = [IO.File]::ReadAllText($padCpp)
    $marker = 'HANDLE in = GetStdHandle(STD_INPUT_HANDLE);'
    if (!$source.Contains($marker)) { throw 'Unexpected gamepad client source.' }
    # Only send the two motor intensities. Never forward raw reports or LEDs.
    $feedback = @'
  fwrite("ready", 1, 5, stdout); fflush(stdout);
  std::atomic<bool> closing{false};
  std::thread feedback;
  if (argc == 4 && strcmp(argv[3], "rumble") == 0) {
    feedback = std::thread([&]() {
      while (!closing.load()) {
        unsigned char motors[2];
        if (ds4) {
          DS4_OUTPUT_DATA output = {};
          if (!VIGEM_SUCCESS(vigem_target_ds4_get_output(client, pad, &output))) break;
          motors[0] = output.LargeMotor; motors[1] = output.SmallMotor;
        } else {
          XUSB_OUTPUT_DATA output = {};
          if (!VIGEM_SUCCESS(vigem_target_x360_get_output(client, pad, &output))) break;
          motors[0] = output.LargeMotor; motors[1] = output.SmallMotor;
        }
        DWORD written = 0;
        if (!WriteFile(GetStdHandle(STD_OUTPUT_HANDLE), motors, 2, &written, nullptr) || written != 2) break;
      }
    });
  }
'@
    $remove = 'vigem_target_remove(client, pad);'
    if (!$source.Contains($remove)) { throw 'Unexpected gamepad removal code.' }
    $source = $source.Replace($marker, $feedback + [Environment]::NewLine + $marker)
    $source = $source.Replace($remove, 'closing.store(true); ' + $remove + ' if (feedback.joinable()) feedback.join();')
    [IO.File]::WriteAllText($padCpp, "#include <atomic>`n#include <thread>`n" + $source)
    $env:TD_VCVARS = $tools.VcVars
    $env:TD_PLATFORM = $tools.Platform
    $env:TD_SDK = $tools.SdkVersion
    Push-Location $padSrc
    try {
        # The pinned ViGEm headers contain Windows-1252 comments.
        & cmd.exe /d /c 'call "%TD_VCVARS%" %TD_PLATFORM% %TD_SDK% && cl /nologo /O2 /EHsc /MT /W3 /source-charset:.1252 /std:c++17 /DUNICODE /D_UNICODE /Ivigem\include pad.cpp vigem\src\ViGEmClient.cpp /link /OUT:twindesk-pad.exe setupapi.lib'
        if ($LASTEXITCODE -ne 0) { throw "Cannot build the $($tools.Arch) gamepad client." }
        Assert-NativeMachine (Resolve-Path 'twindesk-pad.exe').ProviderPath $tools.Arch
        Move-Item -LiteralPath 'twindesk-pad.exe' -Destination (Join-Path $work $pad)
    } finally {
        Pop-Location
    }
    Push-Location (Join-Path $SourceRoot 'windows\fullkvm\unlock')
    try {
        # UTF-8 string literals must also compile on Chinese Windows (CP936).
        & cmd.exe /d /c 'call "%TD_VCVARS%" %TD_PLATFORM% %TD_SDK% && cl /nologo /LD /MT /O2 /EHsc /utf-8 /std:c++17 /W3 /DUNICODE /D_UNICODE TwinDeskUnlock.cpp /Fe:TwinDeskUnlock.dll /link /DEF:TwinDeskUnlock.def'
        if ($LASTEXITCODE -ne 0) { throw "Cannot build the $($tools.Arch) credential provider." }
        Assert-NativeMachine (Resolve-Path 'TwinDeskUnlock.dll').ProviderPath $tools.Arch
        Move-Item -LiteralPath 'TwinDeskUnlock.dll' -Destination (Join-Path $work $provider)
    } finally {
        Pop-Location
        Remove-Item Env:TD_VCVARS, Env:TD_PLATFORM, Env:TD_SDK
    }
    $icon = 'helpers\TwinDesk.ico'
    $iconSource = Join-Path $repo 'crates\desktop\assets\TwinDesk.ico'
    if (-not (Test-Path -LiteralPath $iconSource -PathType Leaf)) {
        throw "Missing $iconSource. The light TwinDesk icon ships with this repository."
    }
    Copy-Item -LiteralPath $iconSource -Destination (Join-Path $work $icon)
    $artifacts = @($helper, $media, $pad, $padLicense, $agent, $service, $provider, $icon)

    # Publish only after every requested executable has compiled.
    foreach ($artifact in $artifacts) {
        $destination = Join-Path $target $artifact
        [void][IO.Directory]::CreateDirectory((Split-Path -Parent $destination))
        Move-Item -LiteralPath (Join-Path $work $artifact) -Destination $destination -Force
        Write-Host "Built $destination ($($tools.Arch), SDK $($tools.SdkVersion))"
    }
} finally {
    $scratch = Get-Item -LiteralPath $work -Force
    if ($scratch.Parent.FullName -ne (Resolve-Path -LiteralPath $target).ProviderPath -or
        $scratch.Name -notmatch '^helper\.[0-9a-f]{32}$' -or
        ($scratch.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Unexpected helper work directory: $work"
    }
    Remove-Item -LiteralPath $scratch.FullName -Recurse -Force
}
