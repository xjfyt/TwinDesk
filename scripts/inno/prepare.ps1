#Requires -Version 5.1
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$DefaultFile,
    [Parameter(Mandatory)][string]$Destination
)

$ErrorActionPreference = 'Stop'
# Inno rejects unknown [Messages] keys. Match the installed compiler, not the
# set of optional language files chosen when installing Inno Setup.
$required = @{}
$messages = $false
foreach ($line in Get-Content -LiteralPath $DefaultFile -Encoding UTF8) {
    if ($line -match '^\[') { $messages = $line -eq '[Messages]' }
    if ($messages -and $line -match '^(\w+)=') { $required[$Matches[1]] = $true }
}
if (!$required.ContainsKey('ButtonNext')) { throw "Invalid Inno Setup messages: $DefaultFile" }

# Messages from Inno 6.3/6.4 that were removed in 6.5.
$legacy = [ordered]@{
    DownloadingLabel = '正在下载其他文件...'
    ErrorFileHash1 = '文件哈希校验失败：%1'
    ErrorFileHash2 = '文件哈希无效。预期值为 %1，实际值为 %2'
    ExtractionLabel = '正在解压其他文件...'
}
$messages = $false
$rows = foreach ($line in Get-Content -LiteralPath "$PSScriptRoot\ChineseSimplified.isl" -Encoding UTF8) {
    if ($line -eq '[CustomMessages]') {
        foreach ($key in $legacy.Keys) {
            if ($required.ContainsKey($key)) {
                "$key=$($legacy[$key])"
                $required.Remove($key)
            }
        }
    }
    if ($line -match '^\[') { $messages = $line -eq '[Messages]' }
    if ($messages -and $line -match '^(\w+)=') {
        $key = $Matches[1]
        if (!$required.ContainsKey($key)) { continue }
        $required.Remove($key)
    }
    $line
}
if ($required.Count) {
    Write-Warning "Missing translations, using Inno defaults: $($required.Keys -join ', ')"
}
$header = '; Adapted by TwinDesk for the installed compiler. See scripts/inno/LICENSE.txt.'
[IO.File]::WriteAllLines($Destination, [string[]](@($header) + $rows), [Text.UTF8Encoding]::new($true))
