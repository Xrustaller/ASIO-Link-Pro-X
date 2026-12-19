#ifndef ReleaseVersion
#define ReleaseVersion "0.1.0"
#endif
#define Name "ASIO Link Pro X"
#define DriverId "{{7A8E54F6-FD54-4464-91E0-E84B6B5FB0AC}"
[Setup]
ShowLanguageDialog=yes
UsePreviousLanguage=no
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

[Languages]
#ifdef Vad
Name: "ru"; MessagesFile: "compiler:Languages\Russian.isl"; InfoBeforeFile: "setup-info.txt"
Name: "en"; MessagesFile: "compiler:Default.isl"; InfoBeforeFile: "setup-info-en.txt"

#else
Name: "ru"; MessagesFile: "compiler:Languages\Russian.isl"; InfoBeforeFile: "setup-app-ru.txt"
Name: "en"; MessagesFile: "compiler:Default.isl"; InfoBeforeFile: "setup-app-en.txt"
#endif
[CustomMessages]
ru.PreviousBuild=Удалите предыдущую версию ASIO Link Pro X.
en.PreviousBuild=Uninstall the previous version of ASIO Link Pro X.

ru.Layout=Конфигурация ASIOVADPRO
en.Layout=ASIOVADPRO configuration
ru.Choose=Устройства × каналы
en.Choose=Devices × channels
ru.Stereo=16 × 2   ·   16 стереоустройств
en.Stereo=16 × 2   ·   16 stereo devices
ru.Multi=4 × 8   ·   4 восьмиканальных устройства
en.Multi=4 × 8   ·   4 eight-channel devices
ru.Skip=Только приложение и ASIO DLL
en.Skip=Application and ASIO DLL only
ru.DriverError=Не удалось установить ASIOVADPRO 2.4.4.2. Код %1. Подробности в Windows\INF\setupapi.dev.log.
en.DriverError=Could not install ASIOVADPRO 2.4.4.2. Code %1. See Windows\INF\setupapi.dev.log.
ru.RestartLater=Для завершения установки ASIOVADPRO требуется перезагрузка Windows.
en.RestartLater=Restart Windows to finish installing ASIOVADPRO.
ru.CheckFailed=Ошибка проверки пакета ASIOVADPRO.
en.CheckFailed=ASIOVADPRO package verification failed.

[Files]
Source: "..\target\package-runtime\vcruntime140.dll"; Flags: dontcopy
Source: "..\target\package-runtime\vcruntime140.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\package-runtime\vcruntime140_1.dll"; DestDir: "{app}"; Flags: ignoreversion
#ifdef Vad
Source: "..\target\native\release\vad-setup.exe"; Flags: dontcopy
Source: "{#Vad}\16devices_2channels\asiovadpro.sys"; Flags: dontcopy
Source: "{#Vad}\16devices_2channels\asiovadpro.cat"; Flags: dontcopy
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
#ifdef Vad
const
  ConfigKey = 'SOFTWARE\ODeusAudio\ASIOLinkPro';
  ServiceKey = 'SYSTEM\CurrentControlSet\Services\asiovadpro';
  SysHash = 'ea438781557df6f74d12a7db1d53108d9631995cdda0c669c40e8051ced1dd27';
var
  Layout: TInputOptionWizardPage;
  PendingRestart: Boolean;

procedure InitializeWizard;
var D, C: Cardinal;
begin
  Layout := CreateInputOptionPage(wpInfoBefore, CustomMessage('Layout'),
    'ASIOVADPRO 2.4.4.2  ·  x64', CustomMessage('Choose'), True, False);
  Layout.Add(CustomMessage('Stereo'));
  Layout.Add(CustomMessage('Multi'));
  Layout.Add(CustomMessage('Skip'));
  Layout.SelectedValueIndex := 0;
  if RegQueryDWordValue(HKLM64, ServiceKey, 'NumDevices', D) and
     RegQueryDWordValue(HKLM64, ServiceKey, 'NumChannels', C) and
     (D = 4) and (C = 8) then Layout.SelectedValueIndex := 1;
  case ExpandConstant('{param:VAD|}') of
    '16x2': Layout.SelectedValueIndex := 0;
    '4x8': Layout.SelectedValueIndex := 1;
    'skip': Layout.SelectedValueIndex := 2;
  end;
end;

function UpdateReadyMemo(Space, NewLine, MemoUserInfoInfo, MemoDirInfo, MemoTypeInfo,
  MemoComponentsInfo, MemoGroupInfo, MemoTasksInfo: String): String;
begin
  Result := 'ASIO Link Pro X' + NewLine;
  if Layout.SelectedValueIndex <> 2 then Result := Result + 'ASIOVADPRO 2.4.4.2' + NewLine;
  Result := Result + Space + Layout.CheckListBox.Items[Layout.SelectedValueIndex];
end;

procedure RestoreSetting(Name: String; Present: Boolean; Old: Cardinal);
begin
  if Present then RegWriteDWordValue(HKLM64, ConfigKey, Name, Old)
  else RegDeleteValue(HKLM64, ConfigKey, Name);
end;

function InstallVad: String;
var
  Dir, Inf, Hash, Helper, Target: String;
  D, C, OldD, OldC, ReadD, ReadC: Cardinal;
  HadD, HadC, Keep: Boolean;
  Code: Integer;
begin
  Result := '';
  if Layout.SelectedValueIndex = 2 then exit;
  if Layout.SelectedValueIndex = 0 then begin
    D := 16; C := 2; Inf := 'stereo.inf';
    Hash := '6cff6cd5dd0ae80936a5606ae0870700c6e90aba1d0acd550004dedc62f39d9d';
  end else begin
    D := 4; C := 8; Inf := 'multi.inf';
    Hash := 'b7b467879f7a212275bb7ef455aed9181a4c81eef7216e819a5687340367ebc9';
  end;
  Dir := ExpandConstant('{tmp}\');
  Helper := Dir + 'vad-setup.exe';
  Target := ExpandConstant('{sys}\drivers\asiovadpro.sys');
  Log('ASIOVADPRO 2.4.4.2: ' + IntToStr(D) + 'x' + IntToStr(C));
  if not FileExists(Dir+'vcruntime140.dll') then ExtractTemporaryFile('vcruntime140.dll');
  if not FileExists(Helper) then ExtractTemporaryFile('vad-setup.exe');
  if not FileExists(Dir+'asiovadpro.sys') then ExtractTemporaryFile('asiovadpro.sys');
  if not FileExists(Dir+'asiovadpro.cat') then ExtractTemporaryFile('asiovadpro.cat');
  if not FileExists(Dir+Inf) then ExtractTemporaryFile(Inf);
  Result := CustomMessage('CheckFailed');
  if not FileCopy(Dir+Inf, Dir+'asiovadpro.inf', False) then exit;
  if (CompareText(GetSHA256OfFile(Dir+'asiovadpro.inf'), Hash) <> 0) or
     (CompareText(GetSHA256OfFile(Dir+'asiovadpro.sys'), SysHash) <> 0) or
     (CompareText(GetSHA256OfFile(Dir+'asiovadpro.cat'), '9209f361c647e8db2aff91a08a5f5dcaef6c71dd10d1c3d94168f46dffe91512') <> 0) then exit;
  if FileExists(Target) and (CompareText(GetSHA256OfFile(Target), SysHash) <> 0) and
     (CompareText(GetSHA256OfFile(Target), '622517c9811f514ac12462d568ae21dcb3233bd62b0a0d48f74e47df8732c503') <> 0) then exit;
  if not Exec(Helper, '--stage', Dir, SW_HIDE, ewWaitUntilTerminated, Code) or (Code <> 0) then begin
    Result := FmtMessage(CustomMessage('DriverError'), [IntToStr(Code)]);
    exit;
  end;
  HadD := RegQueryDWordValue(HKLM64, ConfigKey, 'NumDevices', OldD);
  HadC := RegQueryDWordValue(HKLM64, ConfigKey, 'NumChannels', OldC);
  Keep := False;
  try
    if not RegWriteDWordValue(HKLM64, ConfigKey, 'NumDevices', D) or
       not RegWriteDWordValue(HKLM64, ConfigKey, 'NumChannels', C) then exit;
    if not Exec(Helper, '--install', Dir, SW_HIDE, ewWaitUntilTerminated, Code) or
       ((Code <> 0) and (Code <> 3010)) then begin
      Result := FmtMessage(CustomMessage('DriverError'), [IntToStr(Code)]);
      exit;
    end;
    PendingRestart := Code = 3010;
    if not PendingRestart then begin
      if not FileExists(Target) or (CompareText(GetSHA256OfFile(Target), SysHash) <> 0) or
         not RegQueryDWordValue(HKLM64, ServiceKey, 'NumDevices', ReadD) or
         not RegQueryDWordValue(HKLM64, ServiceKey, 'NumChannels', ReadC) or
         (ReadD <> D) or (ReadC <> C) then exit;
    end;
    Keep := True;
    Result := '';
  finally
    if not Keep then begin
      RestoreSetting('NumDevices', HadD, OldD);
      RestoreSetting('NumChannels', HadC, OldC);
      RegDeleteKeyIfEmpty(HKLM64, ConfigKey);
    end;
  end;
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

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  if RegKeyExists(HKLM64, 'Software\Classes\CLSID\{7A8E54F6-FD54-4464-91E0-E84B6B5FB0AC}') or
     RegKeyExists(HKLM64, 'Software\ASIO\{#Name}') or
     FileExists(ExpandConstant('{app}\asio_link_driver.dll')) or
     FileExists(ExpandConstant('{app}\{#Name}.exe')) then
    Result := CustomMessage('PreviousBuild')
  else Result := InstallVad;
end;
