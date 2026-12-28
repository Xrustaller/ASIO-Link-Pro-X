#ifndef ReleaseVersion
#define ReleaseVersion "0.8.0"
#endif
#define Name "ASIO Link Pro X"
#define DriverId "{{7A8E54F6-FD54-4464-91E0-E84B6B5FB0AC}"
[Setup]
LanguageDetectionMethod=uilanguage
ShowLanguageDialog=yes
UsePreviousLanguage=yes
UsePreviousTasks=no
AppId=AsioLinkRust-x64
AppName={#Name}
AppPublisher=Xrustaller
SetupIconFile=asiolink.ico
VersionInfoProductName={#Name}
VersionInfoDescription={#Name}
VersionInfoCompany=Xrustaller
AppVersion={#ReleaseVersion}
VersionInfoVersion={#ReleaseVersion}
DefaultDirName={autopf}\{#Name}
DisableDirPage=yes
UsePreviousAppDir=no
ArchitecturesAllowed=x64
ArchitecturesInstallIn64BitMode=x64
PrivilegesRequired=admin
OutputDir=..\target\package
OutputBaseFilename=ASIO-Link-Pro-X-x64-Setup
UninstallDisplayIcon={app}\{#Name}.exe
Compression=lzma
SolidCompression=yes
CloseApplications=no
RestartApplications=no
AllowCancelDuringInstall=yes
WizardStyle=modern

#ifdef Vad
#define SetupInfo "setup-info.txt"
#else
#define SetupInfo "setup-app.txt"
#endif

[Languages]
; The first entry is the fallback when the Windows UI language is unsupported.
Name: "en"; MessagesFile: "compiler:Default.isl,..\locales\en\setup.isl"; InfoBeforeFile: "..\locales\en\{#SetupInfo}"
Name: "ru"; MessagesFile: "compiler:Languages\Russian.isl,..\locales\ru\setup.isl"; InfoBeforeFile: "..\locales\ru\{#SetupInfo}"

[Tasks]
Name: "resetsettings"; Description: "{cm:Reset}"; Flags: unchecked
#ifdef Vad
Name: "reinstallvad"; Description: "{cm:Reinstall}"; Flags: unchecked; Check: Maintenance
Name: "installvad"; Description: "{cm:Install}"; Check: not Maintenance
#endif

[Files]
Source: "..\target\package-runtime\vcruntime140.dll"; Flags: dontcopy
Source: "..\target\package-runtime\vcruntime140.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\package-runtime\vcruntime140_1.dll"; DestDir: "{app}"; Flags: ignoreversion
#ifdef Vad
Source: "..\target\native\release\vad-setup.exe"; Flags: dontcopy
#ifdef LegacyVad
Source: "{#LegacyVad}\asiovadpro.sys"; DestName: "legacy.sys"; Flags: dontcopy
Source: "{#LegacyVad}\asiovadpro.cat"; DestName: "legacy.cat"; Flags: dontcopy
Source: "{#LegacyVad}\stereo.inf"; DestName: "legacy-stereo.inf"; Flags: dontcopy
Source: "{#LegacyVad}\asiovadpro.inf"; DestName: "legacy-multi.inf"; Flags: dontcopy
#endif
Source: "{#Vad}\16devices_2channels\asiovadpro.sys"; DestName: "modern.sys"; Flags: dontcopy
Source: "{#Vad}\16devices_2channels\asiovadpro.cat"; DestName: "modern.cat"; Flags: dontcopy
Source: "{#Vad}\16devices_2channels\asiovadpro.inf"; DestName: "stereo.inf"; Flags: dontcopy
Source: "{#Vad}\4devices_8channels\asiovadpro.inf"; DestName: "multi.inf"; Flags: dontcopy
#endif
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\THIRD_PARTY.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\docs\windows-rs-LICENSE.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\host\vendor\r8brain\License.txt"; DestDir: "{app}"; DestName: "r8brain-LICENSE.txt"; Flags: ignoreversion
Source: "..\target\native\release\asio-desktop.exe"; DestDir: "{app}"; DestName: "{#Name}.exe"; Flags: ignoreversion
Source: "..\target\native\release\asio_link_driver.dll"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#Name}"; Filename: "{app}\{#Name}.exe"

[Registry]
Root: HKLM64; Subkey: "Software\ASIO Link Pro X"; ValueType: string; ValueName: "Language"; ValueData: "{language}"; Flags: uninsdeletevalue uninsdeletekeyifempty
Root: HKLM64; Subkey: "Software\Classes\CLSID\{#DriverId}"; ValueType: string; ValueName: ""; ValueData: "{#Name}"; Flags: uninsdeletevalue uninsdeletekeyifempty
Root: HKLM64; Subkey: "Software\Classes\CLSID\{#DriverId}\InprocServer32"; ValueType: string; ValueName: ""; ValueData: "{app}\asio_link_driver.dll"; Flags: uninsdeletevalue uninsdeletekeyifempty
Root: HKLM64; Subkey: "Software\Classes\CLSID\{#DriverId}\InprocServer32"; ValueType: string; ValueName: "ThreadingModel"; ValueData: "Apartment"; Flags: uninsdeletevalue uninsdeletekeyifempty
Root: HKLM64; Subkey: "Software\ASIO\{#Name}"; ValueType: string; ValueName: "CLSID"; ValueData: "{#DriverId}"; Flags: uninsdeletevalue uninsdeletekeyifempty
Root: HKLM64; Subkey: "Software\ASIO\{#Name}"; ValueType: string; ValueName: "Description"; ValueData: "{#Name}"; Flags: uninsdeletevalue uninsdeletekeyifempty

[Code]
const
  UninstallKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\AsioLinkRust-x64_is1';
  ComKey = 'Software\Classes\CLSID\{7A8E54F6-FD54-4464-91E0-E84B6B5FB0AC}';
  AsioKey = 'Software\ASIO\{#Name}';
#ifdef Vad
  // vad-setup reports a completed install and a pending removal separately.
  VadRebootRequired = 3010;
  VadRemovalPending = 3011;
  VadUnsignedDriver = 52;
  VadLayoutNotReady = 21;
  VadPublisherError = -536870334;
  ConfigKey = 'SOFTWARE\ODeusAudio\ASIOLinkPro';
  ServiceKey = 'SYSTEM\CurrentControlSet\Services\asiovadpro';
  ModernSys = 'ea438781557df6f74d12a7db1d53108d9631995cdda0c669c40e8051ced1dd27';
  LegacySys = '622517c9811f514ac12462d568ae21dcb3233bd62b0a0d48f74e47df8732c503';
var
  DriverPage, Layout: TInputOptionWizardPage;
  PendingRestart: Boolean;

function Maintenance: Boolean;
begin
  Result := RegKeyExists(HKLM64, UninstallKey) or RegKeyExists(HKLM64, ServiceKey);
end;

function WantsVad: Boolean;
begin
  case ExpandConstant('{param:VAD|}') of
    '16x2', '4x8': Result := True;
    'skip': Result := False;
  else
    Result := WizardIsTaskSelected('reinstallvad') or WizardIsTaskSelected('installvad');
  end;
end;

function UseLegacy: Boolean;
begin
#ifdef LegacyVad
  Result := DriverPage.SelectedValueIndex = 0;
#else
  Result := False;
#endif
end;

procedure InitializeWizard;
var DeviceCount, ChannelsPerDevice: Cardinal;
begin
  DriverPage := CreateInputOptionPage(wpSelectTasks, CustomMessage('Version'),
    'ASIOVADPRO  ·  x64', CustomMessage('SignWarning'), True, False);
#ifdef LegacyVad
  DriverPage.Add(CustomMessage('Legacy'));
#endif
  DriverPage.Add(CustomMessage('Modern'));
  DriverPage.SelectedValueIndex := 0;
#ifdef LegacyVad
  if ExpandConstant('{param:VADYEAR|}') = '2017' then DriverPage.SelectedValueIndex := 1;
#endif
  Layout := CreateInputOptionPage(DriverPage.ID, CustomMessage('Layout'),
    'ASIOVADPRO  ·  x64', CustomMessage('Choose'), True, False);
  Layout.Add(CustomMessage('Stereo'));
  Layout.Add(CustomMessage('Multi'));
  Layout.SelectedValueIndex := 0;
  if RegQueryDWordValue(HKLM64, ServiceKey, 'NumDevices', DeviceCount) and
     RegQueryDWordValue(HKLM64, ServiceKey, 'NumChannels', ChannelsPerDevice) and
     (DeviceCount = 4) and (ChannelsPerDevice = 8) then Layout.SelectedValueIndex := 1;
  case ExpandConstant('{param:VAD|}') of
    '16x2': Layout.SelectedValueIndex := 0;
    '4x8': Layout.SelectedValueIndex := 1;
  end;
end;

function ShouldSkipPage(PageID: Integer): Boolean;
begin
  Result := ((PageID = DriverPage.ID) or (PageID = Layout.ID)) and not WantsVad;
end;

function NextButtonClick(CurPageID: Integer): Boolean;
begin
  Result := True;
  if (CurPageID = DriverPage.ID) and WantsVad and not UseLegacy and not WizardSilent then
    Result := MsgBox(CustomMessage('SignWarning') + #13#10 +
#ifdef LegacyVad
      CustomMessage('SignedAlternative') + #13#10 +
#endif
      CustomMessage('Continue2017'), mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES;
end;
#endif

function UpdateReadyMemo(Space, NewLine, MemoUserInfoInfo, MemoDirInfo, MemoTypeInfo,
  MemoComponentsInfo, MemoGroupInfo, MemoTasksInfo: String): String;
begin
  Result := 'ASIO Link Pro X';
  if WizardIsTaskSelected('resetsettings') then Result := Result + NewLine + Space + CustomMessage('ResetInfo');
#ifdef Vad
  if WantsVad then begin
    Result := Result + NewLine + 'ASIOVADPRO  ' + DriverPage.CheckListBox.Items[DriverPage.SelectedValueIndex] +
      NewLine + Space + Layout.CheckListBox.Items[Layout.SelectedValueIndex];
    if RegKeyExists(HKLM64, ServiceKey) then
      Result := Result + NewLine + Space + CustomMessage('RecreateDevices');
    if not UseLegacy then Result := Result + NewLine + CustomMessage('SignWarning');
  end;
#endif
end;

procedure CurStepChanged(CurStep: TSetupStep);
var Code: Integer;
begin
  if CurStep <> ssPostInstall then exit;
  if WizardIsTaskSelected('resetsettings') then begin
    Code := -1;
    if not ExecAsOriginalUser(ExpandConstant('{app}\{#Name}.exe'), '--reset-settings',
        ExpandConstant('{app}'), SW_HIDE, ewWaitUntilTerminated, Code) or (Code <> 0) then begin
      Log('Settings reset failed: ' + IntToStr(Code));
      SuppressibleMsgBox(CustomMessage('ResetError'), mbError, MB_OK, IDOK);
    end;
  end;
end;

#ifdef Vad
function RestoreSetting(Key, Name: String; Present: Boolean; Old: Cardinal): Boolean;
begin
  if Present then Result := RegWriteDWordValue(HKLM64, Key, Name, Old)
  else Result := not RegValueExists(HKLM64, Key, Name) or RegDeleteValue(HKLM64, Key, Name);
end;

function InstallVad: String;
var
  Dir, Inf, InfHash, Helper, Target, SysHash, CatHash, SysFile, CatFile: String;
  DeviceCount, ChannelsPerDevice, ActiveDevices, ActiveChannels: Cardinal;
  OldDevices, OldChannels, OldServiceDevices, OldServiceChannels: Cardinal;
  HadKey, HadDevices, HadChannels, HadServiceDevices, HadServiceChannels: Boolean;
  InstallVerified, Restored: Boolean;
  Code: Integer;
begin
  Result := '';
  PendingRestart := False;
  if not WantsVad then exit;
#ifndef LegacyVad
  if ExpandConstant('{param:VADYEAR|}') = '2016' then begin
    Result := CustomMessage('CheckFailed');
    exit;
  end;
#endif
  SysHash := ModernSys;
  CatHash := '9209f361c647e8db2aff91a08a5f5dcaef6c71dd10d1c3d94168f46dffe91512';
  SysFile := 'modern.sys';
  CatFile := 'modern.cat';
  if Layout.SelectedValueIndex = 0 then begin
    DeviceCount := 16; ChannelsPerDevice := 2; Inf := 'stereo.inf';
    InfHash := '6cff6cd5dd0ae80936a5606ae0870700c6e90aba1d0acd550004dedc62f39d9d';
  end else begin
    DeviceCount := 4; ChannelsPerDevice := 8; Inf := 'multi.inf';
    InfHash := 'b7b467879f7a212275bb7ef455aed9181a4c81eef7216e819a5687340367ebc9';
  end;
  if UseLegacy then begin
    SysHash := LegacySys;
    CatHash := 'ca0c315ab7f1f763958c3a6df75866da6d5bbf71e23e0f62449cacdd9b5ef889';
    SysFile := 'legacy.sys';
    CatFile := 'legacy.cat';
    Inf := 'legacy-' + Inf;
    if DeviceCount = 16 then InfHash := 'eecdf254ea5c2e421141c593224f24193c7f9f32368d7016e1b3af757095a645'
    else InfHash := '5bf41ae7c797fc8e6b6712ed5d4f3f2956cddb5daad2ba756cc7e1ed5573d321';
  end;
  Dir := ExpandConstant('{tmp}\');
  Helper := Dir + 'vad-setup.exe';
  Target := ExpandConstant('{sys}\drivers\asiovadpro.sys');
  Log('ASIOVADPRO ' + Inf + ' ' + IntToStr(DeviceCount) + 'x' + IntToStr(ChannelsPerDevice));
  if not FileExists(Dir+'vcruntime140.dll') then ExtractTemporaryFile('vcruntime140.dll');
  if not FileExists(Helper) then ExtractTemporaryFile('vad-setup.exe');
  if not FileExists(Dir+SysFile) then ExtractTemporaryFile(SysFile);
  if not FileExists(Dir+CatFile) then ExtractTemporaryFile(CatFile);
  if not FileExists(Dir+Inf) then ExtractTemporaryFile(Inf);
  Result := CustomMessage('CheckFailed');
  if not FileCopy(Dir+SysFile, Dir+'asiovadpro.sys', False) or
     not FileCopy(Dir+CatFile, Dir+'asiovadpro.cat', False) then exit;
  if not FileCopy(Dir+Inf, Dir+'asiovadpro.inf', False) then exit;
  if (CompareText(GetSHA256OfFile(Dir+'asiovadpro.inf'), InfHash) <> 0) or
     (CompareText(GetSHA256OfFile(Dir+'asiovadpro.sys'), SysHash) <> 0) or
     (CompareText(GetSHA256OfFile(Dir+'asiovadpro.cat'), CatHash) <> 0) then exit;
  if FileExists(Target) and (CompareText(GetSHA256OfFile(Target), ModernSys) <> 0) and
     (CompareText(GetSHA256OfFile(Target), LegacySys) <> 0) then exit;
  if FileExists(Dir+'vad-state.txt') and not DeleteFile(Dir+'vad-state.txt') then exit;
  if FileExists(Dir+'vad-package.txt') and not DeleteFile(Dir+'vad-package.txt') then exit;
  // The installer writes ConfigKey. The driver reads ServiceKey.
  // Rollback must preserve absent values as well as previous counts.
  HadKey := RegKeyExists(HKLM64, ConfigKey);
  HadDevices := RegQueryDWordValue(HKLM64, ConfigKey, 'NumDevices', OldDevices);
  HadChannels := RegQueryDWordValue(HKLM64, ConfigKey, 'NumChannels', OldChannels);
  HadServiceDevices := RegQueryDWordValue(HKLM64, ServiceKey, 'NumDevices', OldServiceDevices);
  HadServiceChannels := RegQueryDWordValue(HKLM64, ServiceKey, 'NumChannels', OldServiceChannels);
  if (not HadDevices and RegValueExists(HKLM64, ConfigKey, 'NumDevices')) or
     (not HadChannels and RegValueExists(HKLM64, ConfigKey, 'NumChannels')) or
     (not HadServiceDevices and RegValueExists(HKLM64, ServiceKey, 'NumDevices')) or
     (not HadServiceChannels and RegValueExists(HKLM64, ServiceKey, 'NumChannels')) then exit;
  if not Exec(Helper, '--prepare-package', Dir, SW_HIDE, ewWaitUntilTerminated, Code) or (Code <> 0) then begin
    if Code = VadPublisherError then Result := CustomMessage('PublisherError')
    else Result := FmtMessage(CustomMessage('DriverError'), [IntToStr(Code)]);
    exit;
  end;
  InstallVerified := False;
  try
    if not RegWriteDWordValue(HKLM64, ConfigKey, 'NumDevices', DeviceCount) or
       not RegWriteDWordValue(HKLM64, ConfigKey, 'NumChannels', ChannelsPerDevice) then exit;
    if not Exec(Helper, '--prepare-install', Dir, SW_HIDE, ewWaitUntilTerminated, Code) or
       ((Code <> 0) and (Code <> VadRebootRequired)) then begin
      if Code = VadUnsignedDriver then begin
        Result := CustomMessage('SignError');
#ifdef LegacyVad
        if not UseLegacy then Result := Result + ' ' + CustomMessage('SignedAlternative');
#endif
      end else if Code = VadRemovalPending then Result := CustomMessage('RestartRetry')
      else if Code = VadLayoutNotReady then Result := CustomMessage('LayoutError')
      else Result := FmtMessage(CustomMessage('DriverError'), [IntToStr(Code)]);
      exit;
    end;
    PendingRestart := Code = VadRebootRequired;
    if not PendingRestart then begin
      if not FileExists(Target) or (CompareText(GetSHA256OfFile(Target), SysHash) <> 0) or
         not RegQueryDWordValue(HKLM64, ServiceKey, 'NumDevices', ActiveDevices) or
         not RegQueryDWordValue(HKLM64, ServiceKey, 'NumChannels', ActiveChannels) or
         (ActiveDevices <> DeviceCount) or (ActiveChannels <> ChannelsPerDevice) then exit;
    end;
    InstallVerified := True;
    Result := '';
  finally
    if not InstallVerified then begin
      Restored := RestoreSetting(ConfigKey, 'NumDevices', HadDevices, OldDevices);
      if not RestoreSetting(ConfigKey, 'NumChannels', HadChannels, OldChannels) then Restored := False;
      if not HadKey then RegDeleteKeyIfEmpty(HKLM64, ConfigKey);
      Code := 0;
      if FileExists(Dir+'vad-state.txt') then begin
        // Let PnP finish creating audio endpoints before requesting removal.
        // An immediate second update can trigger PNP_VetoDevice and a reboot.
        Sleep(2000);
        Code := -1;
        if not Exec(Helper, '--rollback', Dir, SW_HIDE, ewWaitUntilTerminated, Code) or (Code <> 0) then begin
          if Code = VadRebootRequired then Result := Result + ' ' + CustomMessage('RestartLater')
          else Result := Result + ' ' + FmtMessage(CustomMessage('RollbackError'), [IntToStr(Code)]);
        end else if RegKeyExists(HKLM64, ServiceKey) then begin
          if not RestoreSetting(ServiceKey, 'NumDevices', HadServiceDevices, OldServiceDevices) then Restored := False;
          if not RestoreSetting(ServiceKey, 'NumChannels', HadServiceChannels, OldServiceChannels) then Restored := False;
        end;
        Log('ASIOVADPRO rollback code ' + IntToStr(Code));
      end;
      if not Restored then Result := Result + ' ' + CustomMessage('ConfigError');
      if (Code = 0) and FileExists(Dir+'vad-package.txt') then begin
        if not Exec(Helper, '--discard-package', Dir, SW_HIDE, ewWaitUntilTerminated, Code) or (Code <> 0) then
          Result := Result + ' ' + FmtMessage(CustomMessage('RollbackError'), [IntToStr(Code)]);
        Log('ASIOVADPRO package cleanup code ' + IntToStr(Code));
      end;
    end;
  end;
end;

function GetCustomSetupExitCode: Integer;
begin
  Result := 0;
  if PendingRestart then Result := VadRebootRequired;
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  if (CurPageID = wpFinished) and PendingRestart then
    WizardForm.FinishedLabel.Caption := CustomMessage('RestartLater');
end;

#else
function InstallVad: String;
begin
  Result := '';
end;
#endif

// OPEN_EXISTING with write access checks for a loaded image without changing it.
function OpenExisting(Path: String; Access, Share, Security, Disposition, Flags, Template: LongWord): Integer;
  external 'CreateFileW@kernel32.dll stdcall';
function CloseExisting(Handle: Integer): Boolean;
  external 'CloseHandle@kernel32.dll stdcall';

function CheckAvailable(Name: String): String;
var Path: String; FileHandle: Integer;
begin
  Result := '';
  Path := ExpandConstant('{app}\') + Name;
  if not FileExists(Path) then exit;
  // Try GENERIC_WRITE without sharing, using OPEN_EXISTING so the check
  // cannot create or truncate a file held by a running DAW.
  FileHandle := OpenExisting(Path, $40000000, 0, 0, 3, 0, 0);
  if FileHandle = -1 then
    Result := FmtMessage(CustomMessage('Busy'), [Name])
  else
    CloseExisting(FileHandle);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Dir, Exe, Dll, Value: String;
  OldHi, OldLo, NewHi, NewLo: Cardinal;
begin
  Dir := AddBackslash(ExpandConstant('{app}'));
  Exe := Dir + '{#Name}.exe';
  Dll := Dir + 'asio_link_driver.dll';
  Result := FmtMessage(CustomMessage('Conflict'), [Dir]);
  if RegKeyExists(HKLM64, UninstallKey) then begin
    if not RegQueryStringValue(HKLM64, UninstallKey, 'InstallLocation', Value) or
       (CompareText(AddBackslash(Value), Dir) <> 0) then exit;
    if GetVersionNumbers(Exe, OldHi, OldLo) and
       GetVersionNumbers(ExpandConstant('{srcexe}'), NewHi, NewLo) and
       ((OldHi > NewHi) or ((OldHi = NewHi) and (OldLo > NewLo))) then begin
      Result := CustomMessage('Newer');
      exit;
    end;
    Log('ASIO Link Pro X: in-place upgrade or repair');
  end else if FileExists(Exe) or FileExists(Dll) or RegKeyExists(HKLM64, ComKey)
              or RegKeyExists(HKLM64, AsioKey) then exit;

  Result := FmtMessage(CustomMessage('Conflict'), [AsioKey]);
  if RegQueryStringValue(HKLM64, AsioKey, 'CLSID', Value) and
     (CompareText(Value, '{7A8E54F6-FD54-4464-91E0-E84B6B5FB0AC}') <> 0) then exit;
  Result := FmtMessage(CustomMessage('Conflict'), [ComKey]);
  if RegQueryStringValue(HKLM64, ComKey + '\InprocServer32', '', Value) and
     (CompareText(Value, Dll) <> 0) then exit;

  Result := CheckAvailable('{#Name}.exe');
  if Result = '' then Result := CheckAvailable('asio_link_driver.dll');
  if Result = '' then Result := CheckAvailable('vcruntime140.dll');
  if Result = '' then Result := CheckAvailable('vcruntime140_1.dll');
  if Result = '' then Result := InstallVad;
end;
