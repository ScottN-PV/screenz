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

[Messages]
FinishedLabel=Setup has installed [name].%n%nFind [name] in Start, right-click, then select Pin to taskbar.

[Tasks]
Name: desktop; Description: "Create a desktop icon"; Flags: unchecked
Name: startup; Description: "Start with Windows"; Check: KnownRun
Name: startup; Description: "Start with Windows"; Flags: unchecked; Check: not KnownRun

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

[Code]
const
  RunKey = 'Software\Microsoft\Windows\CurrentVersion\Run';
var
  StoppedPath, StoppedHash: String;
  ClosingPath, ClosingHash: String;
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

function AppPath: String;
begin
  Result := ExpandConstant('{localappdata}\Programs\{#Name}\screenz.exe');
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
  else
    Result := StopApp(True);
#ifdef TestIdentity
  if (Result='') and (ExpandConstant('{param:SimulateCancel|0}')='1') then Abort;
  if (Result='') and FileExists(ExpandConstant('{localappdata}\Screenz Test\test-setup-hang')) then
    Sleep(20000);
#endif
end;

procedure CurStepChanged(step: TSetupStep);
begin
  if step=ssDone then SetupComplete := True;
  if (step=ssPostInstall) and (ExpandConstant('{param:SCREENZUPDATE|0}') <> '1') then begin
    if WizardIsTaskSelected('startup') then begin
      if (not RegValueExists(HKCU,RunKey,'{#Name}')) or KnownRun then
        if not RegWriteStringValue(HKCU,RunKey,'{#Name}','"'+AppPath+'" --background') then
          RaiseException('Cannot set Start with Windows.');
    end else if KnownRun then RegDeleteValue(HKCU,RunKey,'{#Name}');
  end;
end;

procedure DeinitializeSetup;
var
  code: Integer;
  process: THandle;
  path, hash, args: String;
begin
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
end;

#ifdef TestIdentity
#ifdef RenderDir
#include "render.iss"
#endif
#endif
