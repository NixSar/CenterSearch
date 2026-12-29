; The Windows installer, made with Inno Setup 6.7 from target\stage:
;   iscc /DVersion=1.0.0 /DArch=x64 packaging\windows\CenterSearch.iss
; (/DArch=arm64 for Windows on ARM). It is written to target\release-files.

#ifndef Arch
  #define Arch "x64"
#endif
#define Root "..\.."
#define Stage Root + "\target\stage\CenterSearch"
#ifndef Version
  #error Give the version: /DVersion=1.0.0
#endif

[Setup]
AppId={{6F1B7C52-7E0C-4B0E-9C55-2D6C1B7E3A90}
AppName=CenterSearch
AppVersion={#Version}
AppVerName=CenterSearch {#Version}
AppPublisher=NixSar
AppPublisherURL=https://github.com/NixSar/CenterSearch
VersionInfoVersion={#Version}
; The access service starts CenterSearch from this folder of the account.
DefaultDirName={userpf}\CenterSearch
DisableDirPage=yes
UsePreviousAppDir=no
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
MinVersion=10.0
#if Arch == "arm64"
ArchitecturesAllowed=arm64
ArchitecturesInstallIn64BitMode=arm64
#else
ArchitecturesAllowed=x64os
ArchitecturesInstallIn64BitMode=x64os
#endif
WizardStyle=modern
SetupIconFile=centersearch.ico
UninstallDisplayIcon={app}\centersearch.ico
UninstallDisplayName=CenterSearch
Compression=lzma2/max
SolidCompression=yes
CloseApplications=no
OutputDir={#Root}\target\release-files
OutputBaseFilename=CenterSearch-{#Version}-windows-{#Arch}

[InstallDelete]
Type: filesandordirs; Name: "{app}\preview"
Type: filesandordirs; Name: "{app}\licenses"

[Files]
#if Arch == "arm64"
; Which ocr.csplugin is installed: npu.iss.
Source: "{#Stage}\*"; Excludes: "\plugins\ocr.csplugin"; DestDir: "{app}"; Flags: recursesubdirs ignoreversion
#else
Source: "{#Stage}\*"; DestDir: "{app}"; Flags: recursesubdirs ignoreversion
#endif
Source: "centersearch.ico"; DestDir: "{app}"; Flags: ignoreversion

#if Arch == "arm64"
  #include "npu.iss"
#endif

[Icons]
Name: "{autoprograms}\CenterSearch"; Filename: "{app}\centersearch-tray.exe"; IconFilename: "{app}\centersearch.ico"

[Run]
Filename: "{app}\centersearch-tray.exe"; Description: "Open CenterSearch"; Flags: postinstall nowait skipifsilent

; After a section that is not code: only there a line can begin with ";".
#include "rights.iss"

[Code]
var
  { The index goes, as the user agreed to on the page with the choice. }
  Goes, Failed: Boolean;
  { The CenterSearch that was there was closed; the new one was copied. }
  Closed, Copied: Boolean;

{ What has to be out of the way before the files are copied. When an
  administrator is needed and none confirms, nothing is changed. }
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Temp, Who, Args, Said, Why: String;
  IsThere: Boolean;
begin
  Temp := ExpandConstant('{tmp}');
  Who := User(Temp);
  Goes := IndexGoes;
  Args := '';
  IsThere := FileExists(ExpandConstant('{app}\centersearch-service.exe'));
  if WantsAdministrator then
  begin
    if Goes or not IsThere or not AccessIsCurrent then
      Args := 'install ' + Who + ' "' + ExpandConstant('{app}\centersearch-service.exe') + '"';
    if OlderIsThere then
      Args := Args + ' --replace-older';
  end
  else if OlderIsThere then
    Args := 'remove-older'
  else if IsThere and (Damaged or (Present = 'administrator-rights')) then
    Args := 'remove ' + Who;
  Result := '';
  if (Args <> '') and (Who = '') then
    Result := 'The installer could not tell which account CenterSearch is for. Start it again from that account.'
  else if (Args <> '') and not ByAdministrator(Temp, Args, Why) then
  begin
    if OlderIsThere then
      Result := 'The older CenterSearch must be removed first. ' + Why
    else
      Result := 'CenterSearch was not installed. ' + Why;
  end;
  if (Result <> '') or not IsThere then
    Exit;
  Closed := True;
  if not StopRunning(Temp, 'uninstall', Said) then
    Result := 'The running CenterSearch could not be closed:' + #13#10#13#10 + Said
  { The access service may have started it meanwhile. }
  else if not IsFree(ExpandConstant('{app}\centersearch-service.exe')) then
    StopRunning(Temp, 'uninstall', Said);
end;

{ Without the new one the CenterSearch that was there goes on. }
procedure DeinitializeSetup;
var
  Said: String;
begin
  if Closed and not Copied and (Present <> '') then
    Ask(ExpandConstant('{app}'), Programs, 'install --' + Present, Said);
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  What, Said: String;
begin
  if CurStep <> ssPostInstall then
    Exit;
  Copied := True;
  What := 'install --' + Wanted;
  if Goes then
    What := What + ' --delete-index';
  if Ask(ExpandConstant('{app}'), Programs, What, Said) <> 0 then
  begin
    Failed := True;
    Log(Said);
    SuppressibleMsgBox('CenterSearch was copied, but could not be started:' + #13#10#13#10 + Said,
      mbError, MB_OK, IDOK);
  end;
end;

function GetCustomSetupExitCode: Integer;
begin
  if Failed then
    Result := 1
  else
    Result := 0;
end;

{ Removes this account's CenterSearch only. What is deleted beside the
  programs is asked first. }
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  App, Who, Choice, Kept, Said, What, Why: String;
  Needed, Network: Boolean;
begin
  if CurUninstallStep <> usUninstall then
    Exit;
  App := ExpandConstant('{app}');
  Who := User(App);
  if Ask(App, Programs, 'kept', Kept) <> 0 then
    Kept := 'the index';
  { Settings that cannot be read do not say: the access service is asked for. }
  Needed := (Ask(App, Programs, 'choice', Choice) <> 0) or (Choice = 'administrator-rights');
  Network := Ask(App, Elevated, 'allows-network ' + Who, Said) = 0;
  What := 'uninstall';
  if SuppressibleMsgBox('Also delete ' + Kept + ' and all settings?' + #13#10#13#10
    + 'This includes your saved searches, search history and commands. Your own files are not touched.',
    mbConfirmation, MB_YESNO or MB_DEFBUTTON2, IDNO) = IDYES then
    What := 'uninstall --all'
  { The access service, which holds the keys of what is kept, goes. }
  else if Needed and (Ask(App, Programs, 'own-keys', Said) <> 0) then
  begin
    SuppressibleMsgBox('CenterSearch was not removed. Try again, or delete the index too. The key of the text read from your files could not be kept:' + #13#10#13#10
      + Said, mbError, MB_OK, IDOK);
    Abort;
  end;
  { Off the access service's list, and out of Windows' firewall. }
  if (Needed or Network) and not ByAdministrator(App, 'remove ' + Who, Why) and Needed then
  begin
    SuppressibleMsgBox('CenterSearch was not removed. ' + Why, mbError, MB_OK, IDOK);
    Abort;
  end;
  if not StopRunning(App, What, Said) then
  begin
    { Only the program in the folder can take itself out of the sign-in: it
      stays. }
    SuppressibleMsgBox('CenterSearch was not removed:' + #13#10#13#10 + Said, mbError, MB_OK, IDOK);
    Abort;
  end;
end;
