# Fixed local browser list. Never paste, change focus or inspect a web document.
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
$target = @{Chrome='chrome'; Edge='msedge'; Brave='brave'; Firefox='firefox'}[$env:TWINDESK_BROWSER]
if (!$target) { exit 1 }
$ids = @(Get-Process -Name $target | Select-Object -ExpandProperty Id)
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$root = [System.Windows.Automation.AutomationElement]::RootElement
$walk = [System.Windows.Automation.TreeWalker]::ControlViewWalker
$window = $walk.GetFirstChild($root)
while ($window) {
    $info = $window.Current
    if ($ids -contains $info.ProcessId -and !$info.IsOffscreen -and
        $info.ClassName -in @('Chrome_WidgetWin_1', 'MozillaWindowClass')) { break }
    $window = $walk.GetNextSibling($window)
}
if (!$window) { exit 1 }
$queue = New-Object System.Collections.Queue
$queue.Enqueue(@{item=$window;level=0;toolbar=$false})
$seen = 0
while ($queue.Count -gt 0 -and $seen -lt 500) {
    $entry = $queue.Dequeue()
    $seen++
    $el = $entry.item
    $info = $el.Current
    $kind = $info.ControlType
    if ($kind -eq [System.Windows.Automation.ControlType]::Document) { continue }
    if ($kind -eq [System.Windows.Automation.ControlType]::Edit) {
        if ($info.IsPassword -or $info.HasKeyboardFocus -or $info.IsOffscreen) { continue }
        if ($entry.toolbar -or $info.AutomationId -eq 'urlbar-input' -or $info.ClassName -eq 'OmniboxViewViews') {
            $pattern = $el.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
            $value = $pattern.Current.Value
            if ($value -and $value.Length -le 2048) {
                [Console]::WriteLine((ConvertTo-Json -Compress -InputObject $value))
                exit 0
            }
        }
        continue
    }
    if ($entry.level -ge 14) { continue }
    $toolbar = $entry.toolbar -or $kind -eq [System.Windows.Automation.ControlType]::ToolBar
    $child = $walk.GetFirstChild($el)
    while ($child -and ($queue.Count + $seen) -lt 500) {
        $queue.Enqueue(@{item=$child;level=($entry.level+1);toolbar=$toolbar})
        $child = $walk.GetNextSibling($child)
    }
}
exit 1
