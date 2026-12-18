// The test wizard calls its own Next handler. It sends no desktop input.
var Timer: UINT_PTR;
function GetThreadDesktop(tid: DWORD): THandle;
  external 'GetThreadDesktop@user32.dll stdcall';
function CurrentThreadId: DWORD;
  external 'GetCurrentThreadId@kernel32.dll stdcall';
function ObjectName(h: THandle; index: Integer; value: String; size: DWORD; var used: DWORD): Boolean;
  external 'GetUserObjectInformationW@user32.dll stdcall';

function InitializeSetup: Boolean;
var name: String; used: DWORD;
begin
  SetLength(name,256);
  Result := ObjectName(GetThreadDesktop(CurrentThreadId),2,name,512,used) and
    (Copy(name,1,14)='ScreenzPreview');
end;

function SetTimer(h: HWND; id: UINT_PTR; ms: UINT; callback: NativeInt): UINT_PTR;
  external 'SetTimer@user32.dll stdcall';
function KillTimer(h: HWND; id: UINT_PTR): Boolean;
  external 'KillTimer@user32.dll stdcall';
function GetDC(h: HWND): HDC;
  external 'GetDC@user32.dll stdcall';
function ReleaseDC(h: HWND; dc: HDC): Integer;
  external 'ReleaseDC@user32.dll stdcall';
function BitBlt(dst: HDC; x, y, w, h: Integer; src: HDC; sx, sy: Integer; op: DWORD): Boolean;
  external 'BitBlt@gdi32.dll stdcall';
procedure Snapshot;
var bmp: TBitmap; text: String; dc: HDC;
begin
  bmp := TBitmap.Create;
  try
    bmp.Width := WizardForm.ClientWidth;
    bmp.Height := WizardForm.ClientHeight;
    if WizardForm.CurPageID=wpReady then begin
      text := WizardForm.ReadyMemo.Text;
      StringChangeEx(text,ExpandConstant('{localappdata}'),'%LOCALAPPDATA%',True);
      WizardForm.ReadyMemo.Text := text;
    end;
    WizardForm.Refresh;
    dc := GetDC(WizardForm.Handle);
    try
      if not BitBlt(bmp.Canvas.Handle,0,0,bmp.Width,bmp.Height,dc,0,0,$00CC0020) then
        Log('Could not copy the test form');
    finally
      ReleaseDC(WizardForm.Handle,dc);
    end;
    bmp.SaveToFile('{#RenderDir}\page-'+IntToStr(WizardForm.CurPageID)+'.bmp');
  finally
    bmp.Free;
  end;
end;
procedure Advance(h: HWND; msg: UINT; id: UINT_PTR; time: DWORD);
begin
  KillTimer(0,id);
  Snapshot;
  if WizardForm.CurPageID=wpFinished then WizardForm.RunList.Checked[0] := False;
  WizardForm.NextButton.OnClick(WizardForm.NextButton);
end;
procedure CurPageChanged(page: Integer);
begin
  if WizardSilent then exit;
  if (page=wpSelectTasks) or (page=wpReady) or (page=wpFinished) then
    Timer := SetTimer(0,0,450,CreateCallback(@Advance))
  else if page=wpInstalling then begin
    WizardForm.FilenameLabel.Visible := False;
    Snapshot;
  end;
end;
