; The OCR plugin that reads on the NPU, for the Windows on ARM installer; a
; part of CenterSearch.iss. A box offers it on computers whose NPU it has the
; files for. Ticked, it is downloaded and checked, and installed in place of
; the usual ocr.csplugin. The file, target\release-files\ocr-npu.csplugin, is
; made by packaging\stage.sh and lies beside the installer in the release.

#ifndef NpuAddress
  #define NpuAddress "https://github.com/NixSar/CenterSearch/releases/download/v" + Version + "/ocr-npu.csplugin"
#endif
#if !Defined(NpuSum) || !Defined(NpuBytes)
  #error Give the SHA-256 and the size of ocr-npu.csplugin: /DNpuSum=... /DNpuBytes=...
#endif

; The heading of the page with the box.
[Messages]
WizardSelectTasks=Text in images (OCR)

[Tasks]
Name: "npu"; Description: "Use your computer's NPU instead of the GPU to get text from images (OCR). The GPU stays free for your other work. Separate 140 MB download from GitHub."; Flags: unchecked; Check: HasNpu

[Files]
Source: "{#Stage}\plugins\ocr.csplugin"; DestDir: "{app}\plugins"; Flags: ignoreversion; Check: WantsUsual
Source: "{tmp}\ocr-npu.csplugin"; DestDir: "{app}\plugins"; DestName: "ocr.csplugin"; ExternalSize: {#NpuBytes}; Flags: external ignoreversion; Check: WantsDownloaded

[Code]
const
  { Windows' class of NPUs; each has a key below it, named by a number. }
  Npus = 'SYSTEM\CurrentControlSet\Control\Class\{f01a9d53-3ff6-48d2-9f97-c8a7004be10c}';

var
  NpuPage: TDownloadWizardPage;
  { The downloaded file is to be installed; the installed one is it already. }
  NpuDownloaded, NpuKept: Boolean;

{ The plugin has the files for the NPUs of the Snapdragon X, X1 and X2
  computers. Their drivers are named such as
  "Snapdragon(R) X Elite - X1E78100 - Qualcomm(R) Hexagon(TM) NPU". }
function ChipOf(const Name: String): String;
begin
  Result := '';
  if (Pos('Snapdragon', Name) = 0) or (Pos('Hexagon', Name) = 0) then
    Exit;
  if Pos(' X1', Name) > 0 then
    Result := 'X1'
  else if Pos(' X2', Name) > 0 then
    Result := 'X2';
end;

{ "X1", "X2", or nothing when the plugin has no files for this computer. }
function Chip: String;
#ifdef NpuName
begin
  Result := ChipOf('{#NpuName}');
end;
#else
var
  Keys: TArrayOfString;
  Name: String;
  I: Integer;
begin
  Result := '';
  if RegGetSubkeyNames(HKLM, Npus, Keys) then
    for I := 0 to GetArrayLength(Keys) - 1 do
      if (Result = '') and RegQueryStringValue(HKLM, Npus + '\' + Keys[I], 'DriverDesc', Name) then
        Result := ChipOf(Name);
end;
#endif

function HasNpu: Boolean;
begin
  Result := Chip <> '';
end;

function WantsUsual: Boolean;
begin
  Result := not NpuDownloaded and not NpuKept;
end;

function WantsDownloaded: Boolean;
begin
  Result := NpuDownloaded;
end;

function IsInstalled: Boolean;
var
  Plugin: String;
begin
  Result := False;
  Plugin := ExpandConstant('{app}\plugins\ocr.csplugin');
  if FileExists(Plugin) then
    try
      Result := CompareText(GetSHA256OfFile(Plugin), '{#NpuSum}') = 0;
    except
      Log('The installed plugin could not be read: ' + GetExceptionMessage);
    end;
end;

<event('InitializeWizard')>
procedure MakeNpuPage;
var
  Top: Integer;
begin
  NpuPage := CreateDownloadPage('Downloading', 'The OCR plugin for your computer''s NPU is downloaded from GitHub.', nil);
  if not HasNpu then
    Exit;
  { In place of Setup's own text above the box, which moves up to it. }
  WizardForm.SelectTasksLabel.Caption := 'Snapdragon ' + Chip + ' detected';
  Log(WizardForm.SelectTasksLabel.Caption);
  WizardForm.SelectTasksLabel.AdjustHeight;
  Top := WizardForm.SelectTasksLabel.Top + WizardForm.SelectTasksLabel.Height + ScaleY(8);
  WizardForm.TasksList.Height := WizardForm.TasksList.Height + WizardForm.TasksList.Top - Top;
  WizardForm.TasksList.Top := Top;
end;

{ The page with the box has a heading only, without Setup's line below it. }
<event('CurPageChanged')>
procedure HideTasksLine(CurPageID: Integer);
begin
  WizardForm.PageDescriptionLabel.Visible := CurPageID <> wpSelectTasks;
end;

{ Downloads the plugin once "Install" is clicked. When that fails, the user
  chooses between another try, the usual plugin and "Cancel", which goes back
  to the page before, as stopping the download does. An installation started
  with /SILENT or /VERYSILENT asks nothing: it takes the usual plugin. }
<event('NextButtonClick')>
function GetNpuPlugin(CurPageID: Integer): Boolean;
var
  Why: String;
begin
  Result := True;
  if CurPageID <> wpReady then
    Exit;
  NpuDownloaded := False;
  NpuKept := False;
  if not WizardIsTaskSelected('npu') then
    Exit;
  NpuKept := IsInstalled;
  if NpuKept then
    Exit;
  NpuPage.Clear;
  NpuPage.Add('{#NpuAddress}', 'ocr-npu.csplugin', '{#NpuSum}');
  repeat
    Why := '';
    NpuPage.Show;
    try
      try
        NpuPage.Download;
        NpuDownloaded := True;
      except
        Why := GetExceptionMessage;
        Log('The OCR plugin for the NPU: ' + Why);
      end;
    finally
      NpuPage.Hide;
    end;
    if NpuDownloaded or WizardSilent then
      Exit;
    Result := not NpuPage.AbortedByUser;
    if Result then
      case TaskDialogMsgBox('The OCR plugin for the NPU could not be downloaded', Why, mbError, MB_YESNOCANCEL, [
        'Try again', 'Install the usual OCR plugin'#13#10'It reads on the GPU or the CPU.'], 0) of
        IDNO: Exit;
        IDCANCEL: Result := False;
      end;
  until not Result;
end;
