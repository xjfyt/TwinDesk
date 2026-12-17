# Embedded, fixed Windows PowerShell 5.1 script. Only the query kind and local
# window handles come from the caller. File names are never PowerShell input.
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2

function Reply([string] $status, [string[]] $paths = @()) {
    $utf8 = [Text.UTF8Encoding]::new($false, $true)
    $bytes = $utf8.GetBytes(((@($status) + $paths) -join [char]0) + [char]0)
    [Console]::OpenStandardOutput().Write($bytes, 0, $bytes.Length)
    exit 0
}

try {
    $desktop = $env:TWINDESK_DESKTOP -eq '1'
    $folder = $env:TWINDESK_QUERY -eq 'folder'
    $root = [long]$env:TWINDESK_WINDOW
    $tab = [long]$env:TWINDESK_TAB
    if ($desktop -and $folder) {
        $path = [Environment]::GetFolderPath('DesktopDirectory')
        if (!$path) { Reply 'invalid' }
        Reply 'ok' @($path)
    }

    if ($desktop -or $tab) {
        # FindWindowSW has an out HWND that late binding cannot reliably pass.
        # IShellBrowser inherits IOleWindow; GetWindow returns the tab HWND.
        Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class ExplorerView {
    [ComImport, Guid("85CB6900-4D95-11CF-960C-0080C7F4EE85"),
     InterfaceType(ComInterfaceType.InterfaceIsDual)]
    interface IShellWindows {
        void Count(); void Item(); void NewEnum(); void Register();
        void RegisterPending(); void Revoke(); void OnNavigate(); void OnActivated();
        [PreserveSig] int FindWindowSW(ref object location, ref object root, int kind,
            out int hwnd, int flags, [MarshalAs(UnmanagedType.IDispatch)] out object window);
    }
    public static object Desktop(object windows) {
        object location = 0, root = null, window;
        int hwnd;
        int hr = ((IShellWindows)windows).FindWindowSW(ref location, ref root, 8,
            out hwnd, 1, out window); // SWC_DESKTOP, SWFO_NEEDDISPATCH
        Marshal.ThrowExceptionForHR(hr);
        return window;
    }
    [ComImport, Guid("6D5140C1-7436-11CE-8034-00AA006009FA"),
     InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IServiceProvider {
        void QueryService(ref Guid service, ref Guid iid, out IShellBrowser browser);
    }
    [ComImport, Guid("000214E2-0000-0000-C000-000000000046"),
     InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IShellBrowser {
        void GetWindow(out IntPtr hwnd);
    }
    public static long Tab(object window) {
        Guid service = new Guid("4C96BE40-915C-11CF-99D3-00AA004AE837");
        Guid iid = typeof(IShellBrowser).GUID;
        IShellBrowser browser;
        ((IServiceProvider)window).QueryService(ref service, ref iid, out browser);
        IntPtr hwnd;
        browser.GetWindow(out hwnd);
        return hwnd.ToInt64();
    }
}
'@
    }

    $shell = New-Object -ComObject Shell.Application
    $windows = $shell.Windows()
    if ($desktop) {
        $view = [ExplorerView]::Desktop($windows).Document
    } else {
        $view = $null
        for ($i = 0; $i -lt $windows.Count; $i++) {
            $window = $windows.Item($i)
            if (!$window -or [long]$window.HWND -ne $root) { continue }
            if ($tab -and [ExplorerView]::Tab($window) -ne $tab) { continue }
            if ($null -ne $view) { Reply 'changed' }
            $view = $window.Document
        }
    }
    if ($null -eq $view) { Reply 'changed' }
    if ($folder) {
        $item = $view.Folder.Self
        if (!$item.IsFileSystem) { Reply 'invalid' }
        $path = $item.Path
        # Exists() silently maps access-denied to false.
        if (!([IO.File]::GetAttributes($path) -band [IO.FileAttributes]::Directory)) { Reply 'invalid' }
        Reply 'ok' @($path)
    }

    $items = $view.SelectedItems()
    $count = $items.Count
    if ($count -gt 10000) { Reply 'limit' }
    $paths = [Collections.Generic.List[string]]::new()
    $length = 0
    for ($i = 0; $i -lt $count; $i++) {
        $item = $items.Item($i)
        $path = $item.Path
        if (!$item.IsFileSystem -or !$path) { Reply 'invalid' }
        $length += $path.Length + 1
        if ($length -gt 8MB) { Reply 'limit' }
        $paths.Add($path)
    }
    Reply 'ok' $paths.ToArray()
} catch {
    if ($_.Exception.GetBaseException().HResult -eq -2147024891 -or
        $_.CategoryInfo.Category -in 'PermissionDenied', 'SecurityError') { Reply 'denied' }
    Reply 'invalid'
}
