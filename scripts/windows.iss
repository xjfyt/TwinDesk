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
UninstallDisplayIcon={app}\TwinDesk.exe,0
LicenseFile=..\LICENSE
OutputDir=..\target\installer
OutputBaseFilename=TwinDesk-{#DesktopVersion}-{#DesktopArch}
Compression=lzma2
SolidCompression=yes
CloseApplications=yes
RestartApplications=no

[Files]
Source: "..\target\UpgradeServices.exe"; Flags: dontcopy
Source: "..\target\{#RustTarget}\release\twindesk-display.exe"; DestDir: "{app}\helpers"; DestName: "TwinDesk-display.exe"; Flags: ignoreversion
Source: "..\crates\display-setup\mttvdd\LICENSE"; DestDir: "{app}\helpers"; DestName: "MttVDD-LICENSE.txt"; Flags: ignoreversion
Source: "..\crates\display-setup\LICENSE-VddSwitch"; DestDir: "{app}\helpers"; DestName: "VddSwitch-LICENSE.txt"; Flags: ignoreversion
Source: "..\target\{#RustTarget}\release\twindesk-desktop.exe"; DestDir: "{app}"; DestName: "TwinDesk.exe"; Flags: ignoreversion
Source: "..\target\helpers\macshare-winhelper.exe"; DestDir: "{app}\helpers"; Flags: ignoreversion
Source: "..\target\helpers\TwinDesk-media.exe"; DestDir: "{app}\helpers"; Flags: ignoreversion
Source: "..\target\helpers\twindesk-pad.exe"; DestDir: "{app}\helpers"; Flags: ignoreversion
Source: "..\target\helpers\ViGEmClient-LICENSE.txt"; DestDir: "{app}\helpers"; Flags: ignoreversion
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
Name: "{commonprograms}\TwinDesk"; Filename: "{app}\TwinDesk.exe"; WorkingDir: "{app}"; IconFilename: "{app}\TwinDesk.exe"; IconIndex: 0; AppUserModelID: "org.twindesk.rust"

[Run]
Filename: "{app}\TwinDesk.exe"; Description: "Launch TwinDesk"; Flags: nowait postinstall skipifsilent runasoriginaluser; Check: CanLaunch

[Code]
const
  RunKey = 'Software\Microsoft\Windows\CurrentVersion\Run';
  LoginName = 'TwinDesk';
  LegacyLogin = 'xjfyt.TwinDesk';
  LegacyName = 'TwinDesk Rust';
  LastPayload = 14;
  SHCNE_UPDATEITEM = $2000;
  SHCNF_PATHW = $0005;
  SHCNF_FLUSHNOWAIT = $3000;

var
  OldPathList: array[0..14] of String;
  OldHash: array[0..14] of String;
  SnapshotDir: String;
  IsUpgrade, HaveSnapshot, Validated, ProbeFailed: Boolean;
  RestoreRunning, ToolReady: Boolean;

function BackupFileName(Index: Integer): String;
begin
  Result := SnapshotDir + '\' + IntToStr(Index) + '.bin';
end;

procedure DiscardSnapshot();
var I: Integer;
begin
  if SnapshotDir = '' then Exit;
  for I := 0 to LastPayload do
    if FileExists(BackupFileName(I)) then DeleteFile(BackupFileName(I));
  RemoveDir(SnapshotDir);
  SnapshotDir := '';
end;

procedure SavePayload();
var
  I: Integer;
  Root, Dir: String;
begin
  Root := ExpandConstant('{app}\');
  Dir := Root + '.twindesk-upgrade';
  { No recursive copies, no profile data, no reuse of an existing directory. }
  if not CreateDir(Dir) then
    RaiseException('Cannot create upgrade backup. Check the installation folder.');
  SnapshotDir := Dir;
  OldPathList[0] := Root + 'TwinDesk.exe';
  OldPathList[1] := Root + 'helpers\macshare-winhelper.exe';
  OldPathList[2] := Root + 'helpers\TwinDesk-media.exe';
  OldPathList[3] := Root + 'helpers\twindesk-pad.exe';
  OldPathList[4] := Root + 'helpers\ViGEmClient-LICENSE.txt';
  OldPathList[5] := Root + 'TwinDesk.ico';
  OldPathList[6] := Root + 'windows-helper\bin\macshare-winhelper-agent.exe';
  OldPathList[7] := Root + 'windows\fullkvm\bin\twindesk-fullkvm.exe';
  OldPathList[8] := Root + 'windows\fullkvm\bin\TwinDeskUnlock.dll';
  OldPathList[9] := Root + 'LICENSE';
  OldPathList[10] := Root + 'NOTICE';
  OldPathList[11] := Root + 'twindesk-desktop.exe';
  OldPathList[12] := Root + 'helpers\TwinDesk-display.exe';
  OldPathList[13] := Root + 'helpers\MttVDD-LICENSE.txt';
  OldPathList[14] := Root + 'helpers\VddSwitch-LICENSE.txt';
  for I := 0 to LastPayload do begin
    if FileExists(OldPathList[I]) then begin
      OldHash[I] := GetSHA256OfFile(OldPathList[I]);
      if not FileCopy(OldPathList[I], BackupFileName(I), True) then
        RaiseException('Cannot save the previous version. Close TwinDesk and retry.');
      if OldHash[I] <> GetSHA256OfFile(BackupFileName(I)) then
        RaiseException('The previous version changed during backup.');
    end;
  end;
  HaveSnapshot := True;
end;

function RestorePayload(): Boolean;
var I: Integer;
begin
  Result := True;
  { Restore helpers first. Refuse to import a changed backup. }
  for I := LastPayload downto 0 do begin
    try
      if OldHash[I] = '' then begin
        if FileExists(OldPathList[I]) and not DeleteFile(OldPathList[I]) then
          Result := False;
      end else if FileExists(OldPathList[I]) and (GetSHA256OfFile(OldPathList[I]) = OldHash[I]) then
        Continue
      else if GetSHA256OfFile(BackupFileName(I)) <> OldHash[I] then
        Result := False
      else if not FileCopy(BackupFileName(I), OldPathList[I], False) then
        Result := False
      else if GetSHA256OfFile(OldPathList[I]) <> OldHash[I] then
        Result := False;
    except
      Result := False;
    end;
  end;
end;

function CheckDesktop(): Boolean;
var
  App, Params: String;
  Code: Integer;
begin
  Result := False;
  App := ExpandConstant('{app}\TwinDesk.exe');
  Params := '--check-install {#DesktopVersion}';
  if WizardSilent then Params := Params + ' --headless';
  try
    if CompareText(GetSHA256OfFile(App), '{#DesktopHash}') <> 0 then Exit;
    if ExecAsOriginalUser(App, Params, ExpandConstant('{app}'), SW_HIDE,
        ewWaitUntilTerminated, Code) then Result := Code = 0;
  except
    Result := False;
  end;
end;

function CanLaunch(): Boolean;
begin
  Result := Validated;
end;

function GetCustomSetupExitCode(): Integer;
begin
  if ProbeFailed then Result := 11 else Result := 0;
end;

{ The helper is only in Setup's private temp directory, never in the installed app. }
function ServiceAction(Action: String): Integer;
var
  Tool, Params: String;
  Code: Integer;
begin
  Result := -1;
  try
    if not ToolReady then begin
      ExtractTemporaryFile('UpgradeServices.exe');
      ToolReady := True;
    end;
    Tool := ExpandConstant('{tmp}\UpgradeServices.exe');
    if CompareText(GetSHA256OfFile(Tool), '{#UpgradeToolHash}') <> 0 then Exit;
    Params := Action + ' "' + ExpandConstant('{app}') + '"';
    if Exec(Tool, Params, ExpandConstant('{tmp}'), SW_HIDE, ewWaitUntilTerminated, Code) then
      Result := Code;
  except
    Log('Could not run the temporary service controller.');
  end;
  Log('Login service ' + Action + ' returned ' + IntToStr(Result));
end;

procedure ResumeLoginService();
begin
  if not RestoreRunning then Exit;
  if ServiceAction('resume') = 0 then
    RestoreRunning := False
  else
    SuppressibleMsgBox('TwinDesk could not restart its Login & UAC service. Restart Windows and check Login & UAC in TwinDesk.', mbError, MB_OK, IDOK);
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  { Returning from the files-in-use page must not leave the old service down. }
  if (CurPageID = wpReady) and not HaveSnapshot then ResumeLoginService();
end;

procedure DeinitializeSetup();
begin
  if HaveSnapshot and not Validated then begin
    if not RestorePayload() then begin
      SuppressibleMsgBox('Cannot fully restore the previous files. Keep the backup in ' +
        SnapshotDir + ' and reinstall the previous package.', mbError, MB_OK, IDOK);
      Exit;
    end;
    if ProbeFailed then
      SuppressibleMsgBox('The new build did not pass startup checks. Previous program files restored. Reinstall the previous package to repair registration.', mbError, MB_OK, IDOK);
  end;
  ResumeLoginService();
  DiscardSnapshot();
end;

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

procedure NotifyShell(Event, Flags: Integer; Path: String; Reserved: Integer);
  external 'SHChangeNotify@shell32.dll stdcall';

procedure RefreshApplicationIcons();
var
  Flags: Integer;
begin
  { Existing pins may still use the separate .ico. Notify only these files,
    never invalidate the global cache or edit the user's taskbar pins. }
  Flags := SHCNF_PATHW or SHCNF_FLUSHNOWAIT;
  NotifyShell(SHCNE_UPDATEITEM, Flags, ExpandConstant('{app}\TwinDesk.exe'), 0);
  NotifyShell(SHCNE_UPDATEITEM, Flags, ExpandConstant('{app}\TwinDesk.ico'), 0);
  NotifyShell(SHCNE_UPDATEITEM, Flags, ExpandConstant('{commonprograms}\TwinDesk.lnk'), 0);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssInstall) and IsUpgrade then SavePayload();
  if CurStep = ssPostInstall then begin
    Validated := CheckDesktop();
    if not Validated then begin
      ProbeFailed := True;
      if HaveSnapshot then
        WizardForm.FinishedLabel.Caption := 'Startup check failed. Close this wizard to restore the previous files.'
      else
        SuppressibleMsgBox('TwinDesk did not pass startup checks. Please reinstall a compatible build.', mbError, MB_OK, IDOK);
      Exit;
    end;
    UpdateLogin(LegacyLogin, False);
    UpdateLogin(LegacyName, False);
    UpdateLogin(LoginName, False);
    ResumeLoginService();
    RefreshApplicationIcons();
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

function PrepareLoginService(): String;
var
  State, Code: Integer;
begin
  Result := '';
  if not IsUpgrade or WizardSilent or not FileExists(ExpandConstant('{app}\TwinDesk.exe')) then begin
    Result := 'Use the interactive installer for the existing TwinDesk installation to keep Login & UAC enabled.';
    Exit;
  end;
  State := ServiceAction('inspect');
  if (State <> 0) and (State <> 10) then begin
    Result := 'Cannot verify the existing TwinDesk service or it is busy. Wait for Login & UAC setup to finish and retry.';
    Exit;
  end;
  if State = 10 then begin
    RestoreRunning := True;
    Code := ServiceAction('pause');
  end else
    Code := ServiceAction('idle');
  if Code <> 0 then begin
    ResumeLoginService();
    Result := 'TwinDesk service files are still in use. Close TwinDesk and retry. If necessary, restart Windows.';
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
  IsUpgrade := Upgrade and (FileExists(Folder + '\TwinDesk.exe') or
    FileExists(Folder + '\twindesk-desktop.exe'));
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
  else if RegKeyExists(HKLM, 'SYSTEM\CurrentControlSet\Services\TwinDeskFullKvm') or
          RegKeyExists(HKLM, 'SYSTEM\CurrentControlSet\Services\TwinDeskFullKvmNode') then
    Result := PrepareLoginService();
end;

function InitializeUninstall(): Boolean;
begin
  Result := not ServiceInUse();
  if not Result then
    MsgBox('Turn off Login & UAC in TwinDesk before uninstalling.', mbError, MB_OK);
end;
