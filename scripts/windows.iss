; Per-machine files only. Full KVM is enabled separately from the desktop.
[Setup]
; Keep the original upgrade identity so earlier installs do not get a second uninstaller.
AppId=TwinDesk-Rust-Professional
AppName=TwinDesk
AppVersion={#DesktopVersion}
VersionInfoVersion={#NumericVersion}
VersionInfoProductTextVersion={#DesktopVersion}
AppPublisher=TwinDesk
#if DesktopArch == "arm64"
ArchitecturesAllowed=arm64
ArchitecturesInstallIn64BitMode=arm64
MinVersion=10.0.22000
#elif DesktopArch == "x64"
ArchitecturesAllowed=x64os
ArchitecturesInstallIn64BitMode=x64os
#else
  #error Unsupported Windows architecture
#endif
PrivilegesRequired=admin
DefaultDirName={autopf}\TwinDesk
DisableDirPage=yes
UsePreviousAppDir=yes
UninstallDisplayName=TwinDesk
DisableProgramGroupPage=yes
SetupIconFile=..\target\helpers\TwinDesk.ico
UninstallDisplayIcon={app}\TwinDesk.ico
LicenseFile=..\LICENSE
OutputDir=..\target\installer
OutputBaseFilename=TwinDesk-{#DesktopVersion}-{#DesktopArch}
Compression=lzma2
SolidCompression=yes

[Files]
Source: "..\target\{#RustTarget}\release\twindesk-desktop.exe"; DestDir: "{app}"; DestName: "TwinDesk.exe"; Flags: ignoreversion
Source: "..\target\helpers\macshare-winhelper.exe"; DestDir: "{app}\helpers"; Flags: ignoreversion
Source: "..\target\helpers\TwinDesk-media.exe"; DestDir: "{app}\helpers"; Flags: ignoreversion
Source: "..\target\helpers\TwinDesk.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\windows-helper\bin\macshare-winhelper-agent.exe"; DestDir: "{app}\windows-helper\bin"; Flags: ignoreversion
Source: "..\target\windows\fullkvm\bin\twindesk-fullkvm.exe"; DestDir: "{app}\windows\fullkvm\bin"; Flags: ignoreversion
Source: "..\target\windows\fullkvm\bin\TwinDeskUnlock.dll"; DestDir: "{app}\windows\fullkvm\bin"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\NOTICE"; DestDir: "{app}"; Flags: ignoreversion

[InstallDelete]
Type: files; Name: "{commonprograms}\TwinDesk Rust Professional.lnk"
Type: files; Name: "{commonprograms}\TwinDesk Rust.lnk"
Type: files; Name: "{commonprograms}\xjfyt\TwinDesk.lnk"
Type: dirifempty; Name: "{commonprograms}\xjfyt"
Type: files; Name: "{app}\twindesk-desktop.exe"

[Icons]
Name: "{commonprograms}\TwinDesk"; Filename: "{app}\TwinDesk.exe"; IconFilename: "{app}\TwinDesk.ico"; AppUserModelID: "org.twindesk.rust"

[Run]
Filename: "{app}\TwinDesk.exe"; Description: "Launch TwinDesk"; Flags: nowait postinstall skipifsilent runasoriginaluser

[Code]
const
  RunKey = 'Software\Microsoft\Windows\CurrentVersion\Run';
  LoginName = 'TwinDesk';
  LegacyLogin = 'xjfyt.TwinDesk';
  LegacyName = 'TwinDesk Rust';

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

procedure UpdateLogin(const Name: String; Uninstall: Boolean);
var
  Command, OldPath, NewPath: String;
begin
  if not RegQueryStringValue(HKCU, RunKey, Name, Command) then Exit;
  OldPath := ExpandConstant('"{app}\twindesk-desktop.exe" --login');
  NewPath := ExpandConstant('"{app}\TwinDesk.exe" --login');
  if Uninstall then begin
    if (CompareText(Command, OldPath) = 0) or (CompareText(Command, NewPath) = 0) then
      RegDeleteValue(HKCU, RunKey, Name);
  end else if CompareText(Command, OldPath) = 0 then
    { Keep the value name: Windows tracks disabled startup items by name. }
    RegWriteStringValue(HKCU, RunKey, Name, NewPath);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then begin
    UpdateLogin(LegacyLogin, False);
    UpdateLogin(LegacyName, False);
    UpdateLogin(LoginName, False);
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then begin
    UpdateLogin(LegacyLogin, True);
    UpdateLogin(LegacyName, True);
    UpdateLogin(LoginName, True);
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Folder, Previous: String;
  Upgrade: Boolean;
#if DesktopArch == "arm64"
  Framework: Cardinal;
#endif
begin
  Result := '';
  Folder := ExpandConstant('{app}');
  Upgrade := RegQueryStringValue(HKLM64,
    'Software\Microsoft\Windows\CurrentVersion\Uninstall\TwinDesk-Rust-Professional_is1',
    'Inno Setup: App Path', Previous) and (CompareText(Folder, Previous) = 0);
  if (CompareText(Folder, ExpandConstant('{autopf}\TwinDesk')) <> 0) and
     not (Upgrade and ((CompareText(Folder, ExpandConstant('{autopf}\xjfyt\TwinDesk')) = 0) or
                       (CompareText(Folder, ExpandConstant('{autopf}\TwinDesk Rust')) = 0))) then
    Result := 'Use the default Program Files folder.'
  else if ((not Upgrade) and (FileExists(Folder + '\TwinDesk.exe') or
           FileExists(Folder + '\twindesk-desktop.exe'))) or
          DirExists(Folder + '\resources\app') or FileExists(Folder + '\resources\app.asar') or
          FileExists(Folder + '\Uninstall TwinDesk.exe') then
    Result := 'Another installation already uses this folder.'
#if DesktopArch == "arm64"
  else if not RegQueryDWordValue(HKLM64, 'SOFTWARE\Microsoft\NET Framework Setup\NDP\v4\Full',
                                 'Release', Framework) or (Framework < 533320) then
    Result := 'Install .NET Framework 4.8.1 or later for native Arm64 support.'
#endif
  else if ServiceInUse() then
    Result := 'Turn off Login & UAC in TwinDesk before upgrading.';
end;

function InitializeUninstall(): Boolean;
begin
  Result := not ServiceInUse();
  if not Result then
    MsgBox('Turn off Login & UAC in TwinDesk before uninstalling.', mbError, MB_OK);
end;
