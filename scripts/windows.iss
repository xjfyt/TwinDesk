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
; Older versions recorded English even when the user never chose it.
LanguageDetectionMethod=none
UsePreviousLanguage=no
ShowLanguageDialog=yes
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

[Languages]
Name: "zhcn"; MessagesFile: "..\target\ChineseSimplified.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[CustomMessages]
zhcn.LaunchTwinDesk=启动 TwinDesk
english.LaunchTwinDesk=Launch TwinDesk
zhcn.BackupCreateFailed=无法创建升级备份。请检查安装目录。
english.BackupCreateFailed=Cannot create upgrade backup. Check the installation folder.
zhcn.BackupCopyFailed=无法备份旧版文件。请退出 TwinDesk 后重试。
english.BackupCopyFailed=Cannot save the previous version. Close TwinDesk and retry.
zhcn.BackupChanged=旧版文件在备份期间发生了变化，请重试。
english.BackupChanged=The previous version changed during backup. Please retry.
zhcn.ServiceRestartFailed=无法重新启动 TwinDesk 的登录与 UAC 服务。请重启 Windows，然后在 TwinDesk 中检查「登录与 UAC」设置。
english.ServiceRestartFailed=TwinDesk could not restart its Sign-in & UAC service. Restart Windows and check Sign-in & UAC in TwinDesk.
zhcn.RestoreFailed=未能完整恢复旧版文件。请保留 %1 中的备份，然后重新安装旧版。
english.RestoreFailed=Cannot fully restore the previous files. Keep the backup in %1 and reinstall the previous package.
zhcn.RestoreComplete=新版未通过启动检查，旧版程序文件已恢复。请重新安装旧版以修复安装记录。
english.RestoreComplete=The new build did not pass startup checks. Previous program files restored. Reinstall the previous package to repair registration.
zhcn.ProbeFailedTitle=TwinDesk 未通过启动检查
english.ProbeFailedTitle=TwinDesk failed its startup check
zhcn.ProbeFailedUpgrade=关闭安装向导后，安装程序将尝试恢复旧版文件。
english.ProbeFailedUpgrade=Close this wizard to attempt to restore the previous files.
zhcn.ProbeFailedInstall=TwinDesk 未通过启动检查。请重新安装与此系统兼容的版本。
english.ProbeFailedInstall=TwinDesk did not pass startup checks. Please reinstall a compatible build.
zhcn.InteractiveRequired=要保留登录与 UAC 服务，请直接运行安装包，在原目录中升级 TwinDesk。如果旧版不含 TwinDesk.exe，请先移除旧版服务。
english.InteractiveRequired=Run the installer interactively in the existing TwinDesk folder to keep Sign-in & UAC enabled. If the old version lacks TwinDesk.exe, remove its service first.
zhcn.ServiceBusy=无法核实 TwinDesk 服务信息，或服务正忙。请等待「登录与 UAC」设置完成后重试。
english.ServiceBusy=Cannot verify the existing TwinDesk service or it is busy. Wait for Sign-in & UAC setup to finish and retry.
zhcn.ServiceInUse=TwinDesk 服务文件仍在使用中。请退出 TwinDesk 后重试。必要时请重启 Windows。
english.ServiceInUse=TwinDesk service files are still in use. Close TwinDesk and retry. If necessary, restart Windows.
zhcn.DefaultFolderRequired=请使用 Program Files 下的默认安装目录。
english.DefaultFolderRequired=Use the default Program Files folder.
zhcn.FolderInUse=此目录已被其他安装占用。
english.FolderInUse=Another installation already uses this folder.
zhcn.FrameworkRequired=要运行原生 ARM64 版本，请先安装 .NET Framework 4.8.1 或更高版本。
english.FrameworkRequired=Install .NET Framework 4.8.1 or later for native Arm64 support.
zhcn.UninstallServiceFirst=卸载前，请先在 TwinDesk 的「登录与 UAC」中点击「关闭并移除服务」。
english.UninstallServiceFirst=Before uninstalling, select Remove service under Sign-in & UAC in TwinDesk.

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
Filename: "{app}\TwinDesk.exe"; Description: "{cm:LaunchTwinDesk}"; Flags: nowait postinstall skipifsilent runasoriginaluser; Check: CanLaunch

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
    RaiseException(CustomMessage('BackupCreateFailed'));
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
        RaiseException(CustomMessage('BackupCopyFailed'));
      if OldHash[I] <> GetSHA256OfFile(BackupFileName(I)) then
        RaiseException(CustomMessage('BackupChanged'));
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
    SuppressibleMsgBox(CustomMessage('ServiceRestartFailed'), mbError, MB_OK, IDOK);
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  { Returning from the files-in-use page must not leave the old service down. }
  if (CurPageID = wpReady) and not HaveSnapshot then ResumeLoginService();
  { Inno populates the standard success text after ssPostInstall. }
  if (CurPageID = wpFinished) and ProbeFailed then begin
    WizardForm.FinishedHeadingLabel.Caption := CustomMessage('ProbeFailedTitle');
    if HaveSnapshot then
      WizardForm.FinishedLabel.Caption := CustomMessage('ProbeFailedUpgrade')
    else
      WizardForm.FinishedLabel.Caption := CustomMessage('ProbeFailedInstall');
  end;
end;

procedure DeinitializeSetup();
begin
  if HaveSnapshot and not Validated then begin
    if not RestorePayload() then begin
      SuppressibleMsgBox(FmtMessage(CustomMessage('RestoreFailed'), [SnapshotDir]), mbError, MB_OK, IDOK);
      Exit;
    end;
    if ProbeFailed then
      SuppressibleMsgBox(CustomMessage('RestoreComplete'), mbError, MB_OK, IDOK);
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
      if not HaveSnapshot then
        SuppressibleMsgBox(CustomMessage('ProbeFailedInstall'), mbError, MB_OK, IDOK);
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
    Result := CustomMessage('InteractiveRequired');
    Exit;
  end;
  State := ServiceAction('inspect');
  if (State <> 0) and (State <> 10) then begin
    Result := CustomMessage('ServiceBusy');
    Exit;
  end;
  if State = 10 then begin
    RestoreRunning := True;
    Code := ServiceAction('pause');
  end else
    Code := ServiceAction('idle');
  if Code <> 0 then begin
    ResumeLoginService();
    Result := CustomMessage('ServiceInUse');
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
    Result := CustomMessage('DefaultFolderRequired')
  else if ((not Upgrade) and (FileExists(Folder + '\TwinDesk.exe') or
           FileExists(Folder + '\twindesk-desktop.exe'))) or
          DirExists(Folder + '\resources\app') or FileExists(Folder + '\resources\app.asar') or
          FileExists(Folder + '\Uninstall TwinDesk.exe') then
    Result := CustomMessage('FolderInUse')
#if DesktopArch == "arm64"
  else if not RegQueryDWordValue(HKLM64, 'SOFTWARE\Microsoft\NET Framework Setup\NDP\v4\Full',
                                 'Release', Framework) or (Framework < 533320) then
    Result := CustomMessage('FrameworkRequired')
#endif
  else if RegKeyExists(HKLM, 'SYSTEM\CurrentControlSet\Services\TwinDeskFullKvm') or
          RegKeyExists(HKLM, 'SYSTEM\CurrentControlSet\Services\TwinDeskFullKvmNode') then
    Result := PrepareLoginService();
end;

function InitializeUninstall(): Boolean;
begin
  Result := not ServiceInUse();
  if not Result then
    MsgBox(CustomMessage('UninstallServiceFirst'), mbError, MB_OK);
end;
