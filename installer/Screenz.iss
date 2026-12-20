#ifdef TestIdentity
#define Name "Screenz Test"
#define Id "Screenz.Test.Desktop"
#define ClassPrefix "ScreenzTest"
#else
#define Name "Screenz"
#define Id "Screenz.Screenz.Desktop"
#define ClassPrefix "Screenz"
#endif

[Setup]
AppId={#Id}
AppName={#Name}
AppVersion={#Version}
VersionInfoVersion={#Version}
VersionInfoDescription={#Name} Setup {#Commit}
AppPublisher=Screenz
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
DefaultDirName={localappdata}\Programs\{#Name}
DisableDirPage=yes
UsePreviousAppDir=no
DisableProgramGroupPage=yes
DisableWelcomePage=yes
WizardImageFile=..\target\wizard-202.png,..\target\wizard-269.png,..\target\wizard-336.png,..\target\wizard-403.png,..\target\wizard-430.png
WizardSmallImageFile=..\target\wizard-164.png
DisableReadyPage=no
AlwaysShowDirOnReadyPage=yes
UsePreviousTasks=no
SetupMutex=Local\{#ClassPrefix}.Setup
CloseApplications=no
RestartApplications=no
WizardStyle=modern
SetupIconFile=..\target\{#Name}.ico
UninstallDisplayName={#Name}
UninstallDisplayIcon={app}\screenz.exe
OutputBaseFilename={#Name}-Setup-{#Version}
#ifdef NoCompress
Compression=none
SolidCompression=no
#else
Compression=lzma2
SolidCompression=yes
#endif
#ifdef ScreenzSign
SignTool=screenz
SignedUninstaller=yes
#endif

[Messages]
FinishedLabel=Setup has installed [name].%n%nFind [name] in Start, right-click, then select Pin to taskbar.

[Tasks]
Name: desktop; Description: "Create a desktop icon"; Flags: unchecked
Name: startup; Description: "Start with Windows"; Check: KnownRun
Name: startup; Description: "Start with Windows"; Flags: unchecked; Check: not KnownRun
Name: addpath; Description: "Add screenz-cli to PATH for this user"; Check: HasUserPath
Name: addpath; Description: "Add screenz-cli to PATH for this user"; Flags: unchecked; Check: not HasUserPath

[Files]
Source: "..\target\release\screenz.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\screenz-cli.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\THIRD-PARTY-NOTICES.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\{#Name}"; Filename: "{app}\screenz.exe"; Parameters: "--pinned"; AppUserModelID: "{#Id}"; IconFilename: "{app}\screenz.exe"

[Run]
Filename: "{app}\screenz.exe"; Parameters: "--desktop-editor"; Tasks: desktop; Flags: waituntilterminated
Filename: "{app}\screenz.exe"; Parameters: "--after-setup"; Flags: nowait skipifnotsilent
Filename: "{app}\screenz.exe"; Parameters: "--after-setup"; Description: "Start {#Name}"; Flags: postinstall nowait skipifsilent

[UninstallRun]
Filename: "{app}\screenz.exe"; Parameters: "--remove-shortcuts"; Flags: waituntilterminated; RunOnceId: "RemoveShellItems"

[UninstallDelete]
Type: files; Name: "{app}\screenz-cli.exe.old"
Type: files; Name: "{app}\screenz-cli.exe.*.old"

[Code]
const
  RunKey = 'Software\Microsoft\Windows\CurrentVersion\Run';
  EnvKey = 'Environment';
  HKEY_CURRENT_USER_RAW = $80000001;
  KEY_QUERY_VALUE = $0001;
  REG_SZ_TYPE = 1;
  REG_EXPAND_SZ_TYPE = 2;
  WM_SETTINGCHANGE = $001A;
  SMTO_ABORTIFHUNG = $0002;
  MOVEFILE_REPLACE_EXISTING = $00000001;
var
  StoppedPath, StoppedHash: String;
  ClosingPath, ClosingHash: String;
  DisplacedCliPath: String;
  ClosingPid: DWORD;
  SetupComplete: Boolean;
function Owner(h: HWND; var pid: DWORD): DWORD;
  external 'GetWindowThreadProcessId@user32.dll stdcall';
function OpenProcess(access: DWORD; inherit: Boolean; pid: DWORD): THandle;
  external 'OpenProcess@kernel32.dll stdcall';
function ImageName(process: THandle; flags: DWORD; buffer: String; var count: DWORD): Boolean;
  external 'QueryFullProcessImageNameW@kernel32.dll stdcall';
function WaitForSingleObject(process: THandle; timeout: DWORD): DWORD;
  external 'WaitForSingleObject@kernel32.dll stdcall';
function CloseHandle(process: THandle): Boolean;
  external 'CloseHandle@kernel32.dll stdcall';
function CreateFileW(name: String; access, share: DWORD; sec: UINT_PTR; disp, flags: DWORD; tmpl: THandle): THandle;
  external 'CreateFileW@kernel32.dll stdcall';
function MoveFileExW(src, dst: String; flags: DWORD): Boolean;
  external 'MoveFileExW@kernel32.dll stdcall';
function GetTickCount: DWORD;
  external 'GetTickCount@kernel32.dll stdcall';
function ExpandEnvironmentStringsW(src, dst: String; size: DWORD): DWORD;
  external 'ExpandEnvironmentStringsW@kernel32.dll stdcall';
function RegOpenKeyExW(key: UINT_PTR; subkey: String; opts, sam: DWORD; var resultKey: UINT_PTR): LongInt;
  external 'RegOpenKeyExW@advapi32.dll stdcall';
function RegQueryValueTypeW(key: UINT_PTR; name: String; reserved: UINT_PTR; var kind: DWORD; data, cbData: UINT_PTR): LongInt;
  external 'RegQueryValueExW@advapi32.dll stdcall';
function RegCloseKey(key: UINT_PTR): LongInt;
  external 'RegCloseKey@advapi32.dll stdcall';
function SendMessageTimeoutW(h: HWND; msg: UINT; wparam: UINT_PTR; lparam: String; flags, timeout: UINT; var res: UINT_PTR): NativeInt;
  external 'SendMessageTimeoutW@user32.dll stdcall';

function AppDir: String;
begin
  Result := ExpandConstant('{localappdata}\Programs\{#Name}');
end;

function AppPath: String;
begin
  Result := AppDir + '\screenz.exe';
end;

function ExpandEnvString(s: String): String;
var
  buf: String;
  n: DWORD;
begin
  Result := s;
  if Pos('%', s) = 0 then exit;
  SetLength(buf, 32768);
  n := ExpandEnvironmentStringsW(s, buf, 32768);
  if (n > 0) and (n <= 32768) then begin
    SetLength(buf, n - 1);
    Result := buf;
  end;
end;

function QueryUserPathType(var kind: DWORD): Boolean;
var hkey: UINT_PTR;
begin
  Result := False;
  kind := 0;
  hkey := 0;
  if RegOpenKeyExW(HKEY_CURRENT_USER_RAW, EnvKey, 0, KEY_QUERY_VALUE, hkey) <> 0 then exit;
  try
    Result := RegQueryValueTypeW(hkey, 'Path', 0, kind, 0, 0) = 0;
  finally
    RegCloseKey(hkey);
  end;
end;

function NormalizePathEntry(s: String): String;
begin
  Result := Trim(s);
  if (Length(Result) >= 2) and (Result[1] = '"') and (Result[Length(Result)] = '"') then
    Result := Trim(Copy(Result, 2, Length(Result) - 2));
  Result := ExpandEnvString(Result);
  while (Length(Result) > 3) and (Result[Length(Result)] = '\') do
    Delete(Result, Length(Result), 1);
end;

function PathContainsDir(pathVal, targetDir: String): Boolean;
var
  rest, part, normTarget: String;
  sep: Integer;
begin
  Result := False;
  normTarget := NormalizePathEntry(targetDir);
  rest := pathVal;
  while rest <> '' do begin
    sep := Pos(';', rest);
    if sep > 0 then begin
      part := Copy(rest, 1, sep - 1);
      Delete(rest, 1, sep);
    end else begin
      part := rest;
      rest := '';
    end;
    if (part <> '') and (CompareText(NormalizePathEntry(part), normTarget) = 0) then begin
      Result := True;
      exit;
    end;
  end;
end;

function HasUserPath: Boolean;
var cur: String;
begin
  Result := RegQueryStringValue(HKCU, EnvKey, 'Path', cur) and PathContainsDir(cur, AppDir);
end;

procedure BroadcastEnvChange;
var res: UINT_PTR;
begin
  SendMessageTimeoutW(HWND($FFFF), WM_SETTINGCHANGE, 0, 'Environment', SMTO_ABORTIFHUNG, 5000, res);
end;

procedure UpdateUserPath(add: Boolean);
var
  hadValue, hasType, useExpand, wrote: Boolean;
  origType: DWORD;
  cur, rest, part, rebuilt, normTarget: String;
  sep: Integer;
begin
  cur := '';
  hadValue := RegQueryStringValue(HKCU, EnvKey, 'Path', cur);
  if (not hadValue) and RegValueExists(HKCU, EnvKey, 'Path') then begin
    Log('Skipping HKCU\Environment\Path update: existing Path value is non-string or unreadable.');
    exit;
  end;
  hasType := hadValue and QueryUserPathType(origType);
  if hasType and (origType <> REG_SZ_TYPE) and (origType <> REG_EXPAND_SZ_TYPE) then begin
    Log('Skipping HKCU\Environment\Path update: unsupported registry value type.');
    exit;
  end;
  if add and hadValue and PathContainsDir(cur, AppDir) then exit;
  if (not add) and ((not hadValue) or (not PathContainsDir(cur, AppDir))) then exit;

  normTarget := NormalizePathEntry(AppDir);
  rebuilt := '';
  rest := cur;
  while rest <> '' do begin
    sep := Pos(';', rest);
    if sep > 0 then begin
      part := Copy(rest, 1, sep - 1);
      Delete(rest, 1, sep);
    end else begin
      part := rest;
      rest := '';
    end;
    part := Trim(part);
    if (part <> '') and (CompareText(NormalizePathEntry(part), normTarget) <> 0) then begin
      if rebuilt <> '' then rebuilt := rebuilt + ';';
      rebuilt := rebuilt + part;
    end;
  end;
  if add then begin
    if rebuilt <> '' then rebuilt := rebuilt + ';';
    rebuilt := rebuilt + AppDir;
  end;

  if (not add) and (rebuilt = '') then begin
    if hadValue then begin
      if RegDeleteValue(HKCU, EnvKey, 'Path') then BroadcastEnvChange;
    end;
  end else begin
    if hasType then
      useExpand := origType = REG_EXPAND_SZ_TYPE
    else
      useExpand := Pos('%', rebuilt) > 0;
    if useExpand then
      wrote := RegWriteExpandStringValue(HKCU, EnvKey, 'Path', rebuilt)
    else
      wrote := RegWriteStringValue(HKCU, EnvKey, 'Path', rebuilt);
    if wrote then BroadcastEnvChange;
  end;
end;

function IsFileWriteLocked(path: String): Boolean;
var h: THandle;
begin
  h := CreateFileW(path, $40000000, 0, 0, 3, $80, 0);
  if h = THandle(-1) then
    Result := True
  else begin
    CloseHandle(h);
    Result := False;
  end;
end;

procedure CleanupOldCli(dir: String);
var findRec: TFindRec;
begin
  DeleteFile(dir + '\screenz-cli.exe.old');
  if FindFirst(dir + '\screenz-cli.exe.*.old', findRec) then begin
    try
      repeat
        DeleteFile(dir + '\' + findRec.Name);
      until not FindNext(findRec);
    finally
      FindClose(findRec);
    end;
  end;
end;

procedure FreeCliBinary;
var
  dir, cli, old: String;
  attempt: Integer;
begin
  DisplacedCliPath := '';
  dir := ExpandConstant('{app}');
  cli := dir + '\screenz-cli.exe';
  CleanupOldCli(dir);
  if not FileExists(cli) then exit;
  for attempt := 1 to 15 do begin
    if not IsFileWriteLocked(cli) then exit;
    Sleep(100);
  end;
  if IsFileWriteLocked(cli) then begin
    old := cli + '.old';
    if MoveFileExW(cli, old, MOVEFILE_REPLACE_EXISTING) then
      DisplacedCliPath := old
    else begin
      old := cli + '.' + IntToStr(GetTickCount) + '.old';
      if MoveFileExW(cli, old, MOVEFILE_REPLACE_EXISTING) then
        DisplacedCliPath := old;
    end;
  end;
end;

function PointsTo(path: String): Boolean;
var cmd: String;
begin
  Result := RegQueryStringValue(HKCU,RunKey,'{#Name}',cmd) and
    ((CompareText(cmd, '"' + path + '" --background')=0) or
     (CompareText(cmd, '"' + path + '"')=0));
end;

function Migration(path: String): Boolean;
begin
#ifdef OldExe
  Result := (CompareText(path,'{#OldExe}')=0) and FileExists(path);
  if Result then Result := CompareText(GetSHA256OfFile(path),'{#OldHash}')=0;
#else
  Result := False;
#endif
end;

function KnownRun: Boolean;
begin
  Result := PointsTo(AppPath);
#ifdef OldExe
  if not Result then Result := PointsTo('{#OldExe}') and Migration('{#OldExe}');
#endif
end;

#ifdef OldExe
procedure InitializeWizard;
begin
  if not FileExists(AppPath) and Migration('{#OldExe}') then
    WizardForm.SelectTasksLabel.Caption := 'Finish your captures before you continue.';
end;
#endif

function StopApp(installing: Boolean): String;
var
  h: HWND;
  pid, count, attempt, checkPid: DWORD;
  process: THandle;
  path, digest: String;
begin
  Result := 'Close {#Name} History after saving your edits. Then try again.';
  if FindWindowByClassName('{#ClassPrefix}History') <> 0 then exit;
  h := FindWindowByClassName('{#ClassPrefix}Edge');
  Result := 'Wait for {#Name} to finish saving or close it. Then try again.';
  if h = 0 then begin
    if not CheckForMutexes('Local\{#ClassPrefix}.Region') then Result := '';
    exit;
  end;
  if Owner(h,pid)=0 then exit;
  process := OpenProcess($101000, False, pid);
  if process=0 then exit;
  try
    count := 32768;
    SetLength(path,count);
    if not ImageName(process,0,path,count) then exit;
    SetLength(path,count);
    if CompareText(path,AppPath)<>0 then begin
      if not installing then begin
        Result := '';
        exit;
      end;
      if not Migration(path) then exit;
    end;
    if installing then digest := GetSHA256OfFile(path);
    if FindWindowByClassName('{#ClassPrefix}History')<>0 then exit;
    if installing then begin
      ClosingPath := path;
      ClosingHash := digest;
      ClosingPid := pid;
    end;
    for attempt := 1 to 30 do begin
      if WaitForSingleObject(process,0)=0 then break;
      if FindWindowByClassName('{#ClassPrefix}History')<>0 then exit;
      if (Owner(h,checkPid)<>0) and (checkPid=pid) then
        if FindWindowByClassName('{#ClassPrefix}Edge')=h then PostMessage(h,$10,$535A,0);
      if WaitForSingleObject(process,500)=0 then break;
    end;
    if WaitForSingleObject(process,0)<>0 then exit;
    if installing then begin
      StoppedPath := path;
      StoppedHash := digest;
      ClosingPid := 0;
    end;
    if not CheckForMutexes('Local\{#ClassPrefix}.Region') then Result := '';
  finally
    CloseHandle(process);
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  if CompareText(ExpandConstant('{app}\screenz.exe'),AppPath) <> 0 then
    Result := 'Install in the default folder for this account.'
  else begin
    Result := StopApp(True);
    if Result = '' then FreeCliBinary;
  end;
#ifdef TestIdentity
  if (Result='') and (ExpandConstant('{param:SimulateCancel|0}')='1') then Abort;
  if (Result='') and FileExists(ExpandConstant('{localappdata}\Screenz Test\test-setup-hang')) then
    Sleep(20000);
#endif
end;

procedure CurStepChanged(step: TSetupStep);
begin
  if step=ssDone then SetupComplete := True;
  if step=ssPostInstall then begin
    CleanupOldCli(ExpandConstant('{app}'));
    if ExpandConstant('{param:SCREENZUPDATE|0}') <> '1' then begin
      if WizardIsTaskSelected('startup') then begin
        if (not RegValueExists(HKCU,RunKey,'{#Name}')) or KnownRun then
          if not RegWriteStringValue(HKCU,RunKey,'{#Name}','"'+AppPath+'" --background') then
            RaiseException('Cannot set Start with Windows.');
      end else if KnownRun then RegDeleteValue(HKCU,RunKey,'{#Name}');
      if WizardIsTaskSelected('addpath') then
        UpdateUserPath(True)
      else if HasUserPath then
        UpdateUserPath(False);
    end;
  end;
end;

procedure DeinitializeSetup;
var
  code: Integer;
  process: THandle;
  path, hash, args, cliTarget: String;
begin
  if (not SetupComplete) and (DisplacedCliPath <> '') then begin
    cliTarget := AppDir + '\screenz-cli.exe';
    if (not FileExists(cliTarget)) and FileExists(DisplacedCliPath) then begin
      Log('Restoring displaced screenz-cli.exe after incomplete setup.');
      MoveFileExW(DisplacedCliPath, cliTarget, MOVEFILE_REPLACE_EXISTING);
    end;
  end;
  if SetupComplete or (ExpandConstant('{param:SCREENZUPDATE|0}')='1') then exit;
  path := StoppedPath;
  hash := StoppedHash;
  if (path='') and (ClosingPath<>'') and (ClosingPid<>0) then begin
    process := OpenProcess($100000, False, ClosingPid);
    if process<>0 then begin
      try
        if WaitForSingleObject(process, 10000)=0 then begin
          path := ClosingPath;
          hash := ClosingHash;
        end;
      finally
        CloseHandle(process);
      end;
    end else begin
      path := ClosingPath;
      hash := ClosingHash;
    end;
  end;
  if path='' then exit;
  if CheckForMutexes('Local\{#ClassPrefix}.Region') then exit;
  if FileExists(path) and (GetSHA256OfFile(path)=hash) then begin
    Log('Restarting the previous copy after incomplete setup.');
    if Migration(path) then args := '' else args := '--background';
    if not Exec(path, args, '', SW_SHOWNORMAL, ewNoWait, code) then
      Log('Restart failed: '+IntToStr(code));
  end;
end;

procedure CurUninstallStepChanged(step: TUninstallStep);
var code: Integer; problem: String;
begin
  if step=usAppMutexCheck then begin
    problem := StopApp(False);
    if problem<>'' then begin
      SuppressibleMsgBox(problem,mbError,MB_OK,IDOK);
      Abort;
    end;
  end;
  if step<>usUninstall then exit;
  if not UninstallSilent then begin
    if not Exec(AppPath,'--uninstall-options','',SW_SHOW,ewWaitUntilTerminated,code) or (code<>0) then
      MsgBox('Could not complete the data removal request. Check the Screenz folders.',mbError,MB_OK);
  end;
  if PointsTo(AppPath) then RegDeleteValue(HKCU,RunKey,'{#Name}');
  if HasUserPath then UpdateUserPath(False);
  CleanupOldCli(ExpandConstant('{app}'));
end;

#ifdef TestIdentity
#ifdef RenderDir
#include "render.iss"
#endif
#endif
