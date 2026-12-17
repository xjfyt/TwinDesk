; Per-machine files only. Full KVM is enabled separately from the desktop.
[Setup]
AppId=TwinDesk-Rust-Professional
AppName=TwinDesk Rust Professional
AppVersion={#DesktopVersion}
AppPublisher=TwinDesk Rust
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=admin
DefaultDirName={autopf}\TwinDesk Rust
DisableDirPage=yes
UsePreviousAppDir=no
DisableProgramGroupPage=yes
UninstallDisplayIcon={app}\twindesk-desktop.exe
LicenseFile=..\LICENSE
OutputDir=..\target\installer
OutputBaseFilename=TwinDesk-Rust-Professional-{#DesktopVersion}-x64
Compression=lzma2
SolidCompression=yes

[Files]
Source: "..\target\x86_64-pc-windows-msvc\release\twindesk-desktop.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\professional\helpers\macshare-winhelper.exe"; DestDir: "{app}\helpers"; Flags: ignoreversion
Source: "..\target\professional\windows-helper\bin\macshare-winhelper-agent.exe"; DestDir: "{app}\windows-helper\bin"; Flags: ignoreversion
Source: "..\target\professional\windows\fullkvm\bin\twindesk-fullkvm.exe"; DestDir: "{app}\windows\fullkvm\bin"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\NOTICE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{commonprograms}\TwinDesk Rust Professional"; Filename: "{app}\twindesk-desktop.exe"

[Code]
function ServiceInUse(): Boolean;
var
  Key, Image, Manager: String;
begin
  Key := 'SYSTEM\CurrentControlSet\Services\TwinDeskFullKvm';
  Result := RegKeyExists(HKLM, Key);
  if Result and RegQueryStringValue(HKLM, Key, 'ImagePath', Image) then
  begin
    Manager := ExpandConstant('{app}\windows\fullkvm\bin\twindesk-fullkvm.exe');
    Result := Pos(Lowercase(Manager), Lowercase(Image)) <> 0;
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
