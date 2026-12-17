# Fixed local registration only. No selected path or network data is passed
# to PowerShell. Explorer invokes the executable directly for both entries.
$ErrorActionPreference = 'Stop'
$exe = $env:TD_SHELL_EXE
$mode = $env:TD_SHELL_MODE
$marker = 'TwinDesk-Rust.SendFiles.v1'
$dir = [Environment]::GetFolderPath('SendTo')
if (!$dir -or ![IO.Directory]::Exists($dir)) { exit 1 }
$link = [IO.Path]::Combine($dir, 'TwinDesk.lnk')
$keys = @('Software\Classes\*\shell\TwinDeskRust.Send', 'Software\Classes\Directory\shell\TwinDeskRust.Send')
$user = [Microsoft.Win32.Registry]::CurrentUser
$command = '"' + $exe + '" --send-files "%1"'
$shell = New-Object -ComObject WScript.Shell
$shortcut = $shell.CreateShortcut($link)
$exists = [IO.File]::Exists($link)
if ($exists -and $shortcut.Description -ne $marker) { exit 3 }
$ready = $exists -and $shortcut.TargetPath -eq $exe -and $shortcut.Arguments -eq '--send-files'
foreach ($key in $keys) {
    $verb = $user.OpenSubKey($key)
    if ($null -eq $verb) { $ready = $false; continue }
    if ($verb.GetValue('Owner') -ne $marker) { exit 3 }
    $cmd = $verb.OpenSubKey('command')
    if (!$cmd -or $cmd.GetValue('') -ne $command) { $ready = $false }
    if ($cmd) { $cmd.Dispose() }
    $verb.Dispose()
}
if ($mode -eq 'check') {
    if ($ready) { exit 0 }
    exit 2
}
if ($mode -eq 'remove') {
    foreach ($key in $keys) {
        $user.DeleteSubKey($key + '\command', $false)
        $user.DeleteSubKey($key, $false)
    }
    if ($exists) { [IO.File]::Delete($link) }
    exit 2
}
if ($mode -ne 'install') { exit 1 }
$shortcut.TargetPath = $exe
$shortcut.Arguments = '--send-files'
$shortcut.Description = $marker
$shortcut.IconLocation = $exe + ',0'
$shortcut.Save()
foreach ($key in $keys) {
    $verb = $user.CreateSubKey($key)
    $verb.SetValue('Owner', $marker)
    $verb.SetValue('MUIVerb', '使用 TwinDesk 发送')
    $verb.SetValue('Icon', '"' + $exe + '",0')
    $verb.SetValue('MultiSelectModel', 'Single')
    $cmd = $verb.CreateSubKey('command')
    $cmd.SetValue('', $command)
    $cmd.Dispose()
    $verb.Dispose()
}
exit 0
