# Shared by CI, desktop packaging and standalone helper builds.
function Get-WindowsTools {
    param(
        [ValidateSet('x64', 'arm64')][string]$Arch,
        [ValidatePattern('^10\.\d+\.\d+\.\d+$')][string]$SdkVersion
    )

    $hostCpu = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
    if (!$Arch) { $Arch = if ($hostCpu -eq 'ARM64') { 'arm64' } else { 'x64' } }
    $Arch = $Arch.ToLowerInvariant()
    if ($Arch -eq 'arm64') {
        $component = 'Microsoft.VisualStudio.Component.VC.Tools.ARM64'
        $platform = if ($hostCpu -eq 'ARM64') { 'arm64' } else { 'amd64_arm64' }
        $target = 'aarch64-pc-windows-msvc'
    } else {
        $component = 'Microsoft.VisualStudio.Component.VC.Tools.x86.x64'
        $platform = if ($hostCpu -eq 'ARM64') { 'arm64_x64' } else { 'amd64' }
        $target = 'x86_64-pc-windows-msvc'
    }
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    $vs = & $vswhere -latest -products '*' -requires $component -property installationPath
    if (!$vs) { throw "Install Visual Studio with $component." }

    # WinRT requires unified metadata. FXC is a host tool, not part of the payload.
    $kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10'
    $versions = Get-ChildItem -LiteralPath "$kits\UnionMetadata" -Directory |
        Where-Object { $_.Name -match '^10\.\d+\.\d+\.\d+$' -and (!$SdkVersion -or $_.Name -eq $SdkVersion) } |
        Sort-Object { [version]$_.Name } -Descending
    foreach ($dir in $versions) {
        $sdk = $dir.Name
        $winmd = Join-Path $dir.FullName 'Windows.winmd'
        if (!(Test-Path -LiteralPath $winmd -PathType Leaf) -or
            !(Test-Path -LiteralPath "$kits\Lib\$sdk\um\$Arch\kernel32.lib" -PathType Leaf) -or
            !(Test-Path -LiteralPath "$kits\Lib\$sdk\ucrt\$Arch\ucrt.lib" -PathType Leaf)) { continue }
        $hosts = if ($hostCpu -eq 'ARM64') { 'arm64', 'x64', 'x86' } else { 'x64', 'x86' }
        foreach ($cpu in $hosts) {
            $fxc = "$kits\bin\$sdk\$cpu\fxc.exe"
            if (Test-Path -LiteralPath $fxc -PathType Leaf) {
                return @{
                    Arch = $Arch
                    Target = $target
                    VcVars = Join-Path $vs 'VC\Auxiliary\Build\vcvarsall.bat'
                    Platform = $platform
                    SdkVersion = $sdk
                    Winmd = $winmd
                    Fxc = $fxc
                }
            }
        }
    }
    throw "Install a Windows SDK with Windows.winmd, FXC and $Arch libraries, or check -SdkVersion."
}

function Assert-NativeMachine([string]$Path, [string]$Arch) {
    $machine = if ($Arch -eq 'arm64') { 0xAA64 } else { 0x8664 }
    $reader = [IO.BinaryReader]::new([IO.File]::OpenRead($Path))
    try {
        $reader.BaseStream.Position = 0x3c
        $reader.BaseStream.Position = $reader.ReadUInt32()
        if ($reader.ReadUInt32() -ne 0x4550 -or $reader.ReadUInt16() -ne $machine) {
            throw "Expected a native $Arch PE file: $Path"
        }
    } finally {
        $reader.Dispose()
    }
}
