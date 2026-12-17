; Per-machine files only. Full KVM is enabled separately from the desktop.
[Setup]
; Keep the original upgrade identity so earlier installs do not get a second uninstaller.
AppId=TwinDesk-Rust-Professional
AppName=TwinDesk Rust
AppVersion={#DesktopVersion}
VersionInfoVersion={#NumericVersion}
VersionInfoProductTextVersion={#DesktopVersion}
AppPublisher=TwinDesk Rust
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=admin
DefaultDirName={autopf}\TwinDesk Rust
DisableDirPage=yes
UsePreviousAppDir=no
DisableProgramGroupPage=yes
SetupIconFile=..\target\helpers\TwinDesk.ico
UninstallDisplayIcon={app}\TwinDesk.ico
LicenseFile=..\LICENSE
OutputDir=..\target\installer
OutputBaseFilename=TwinDesk-Rust-{#DesktopVersion}-x64
Compression=lzma2
SolidCompression=yes

[Files]
Source: "..\target\x86_64-pc-windows-msvc\release\twindesk-desktop.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\helpers\macshare-winhelper.exe"; DestDir: "{app}\helpers"; Flags: ignoreversion
Source: "..\target\helpers\TwinDesk.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\windows-helper\bin\macshare-winhelper-agent.exe"; DestDir: "{app}\windows-helper\bin"; Flags: ignoreversion
Source: "..\target\windows\fullkvm\bin\twindesk-fullkvm.exe"; DestDir: "{app}\windows\fullkvm\bin"; Flags: ignoreversion
Source: "..\target\windows\fullkvm\bin\TwinDeskUnlock.dll"; DestDir: "{app}\windows\fullkvm\bin"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\NOTICE"; DestDir: "{app}"; Flags: ignoreversion

[InstallDelete]
Type: files; Name: "{commonprograms}\TwinDesk Rust Professional.lnk"

[Icons]
Name: "{commonprograms}\TwinDesk Rust"; Filename: "{app}\twindesk-desktop.exe"; IconFilename: "{app}\TwinDesk.ico"

[Code]
function UsesManager(const Name: String): Boolean;
var
  Key, Image, Manager: String;
begin
  Key := 'SYSTEM\CurrentControlSet\Services\' + Name;
  Result := RegKeyExists(HKLM, Key);
  if Result and RegQueryStringValue(HKLM, Key, 'ImagePath', Image) then
  begin
    Manager := ExpandConstant('{app}\windows\fullkvm\bin\twindesk-fullkvm.exe');
    Result := Pos(Lowercase(Manager), Lowercase(Image)) <> 0;
  end;
end;

function ServiceInUse(): Boolean;
begin
  Result := UsesManager('TwinDeskFullKvm') or UsesManager('TwinDeskFullKvmNode');
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Key, Command: String;
begin
  if CurUninstallStep = usUninstall then
  begin
    Key := 'Software\Microsoft\Windows\CurrentVersion\Run';
    if RegQueryStringValue(HKCU, Key, 'TwinDesk Rust', Command) and
       (CompareText(Command, ExpandConstant('"{app}\twindesk-desktop.exe" --login')) = 0) then
      RegDeleteValue(HKCU, Key, 'TwinDesk Rust');
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  if CompareText(ExpandConstant('{app}'), ExpandConstant('{autopf}\TwinDesk Rust')) <> 0 then
    Result := 'Use the default Program Files folder.'
  else if ServiceInUse() then
    Result := 'Turn off Login & UAC in TwinDesk Rust before upgrading.';
end;

function InitializeUninstall(): Boolean;
begin
  Result := not ServiceInUse();
  if not Result then
    MsgBox('Turn off Login & UAC in TwinDesk Rust before uninstalling.', mbError, MB_OK);
end;
