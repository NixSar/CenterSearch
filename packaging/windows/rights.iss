; The choice between administrator rights and user rights; a part of
; CenterSearch.iss. An administrator is asked only for the access service and
; for removing a CenterSearch installed for the whole computer. Without a
; window the choice is given with /RIGHTS=administrator or /RIGHTS=user, and
; /DELETEINDEX=yes agrees to the warning.

[Code]
const
  Elevated = 'centersearch-access.exe';
  Programs = 'centersearch-service.exe';

var
  RightsPage: TWizardPage;
  AdministratorRights, UserRights: TNewRadioButton;
  { The choice in the settings: "administrator-rights", "user-rights" or
    nothing; Damaged: they cannot be read. }
  Present: String;
  Damaged: Boolean;

function Quiet(const FileName, Parameters: String): Integer;
begin
  if not Exec(FileName, Parameters, '', SW_HIDE, ewWaitUntilTerminated, Result) then
    Result := -1;
end;

{ Runs a program of CenterSearch; what it says is in Said. Its input is
  empty: it never waits for an answer. }
function Ask(const Folder, Name, What: String; var Said: String): Integer;
var
  Output: AnsiString;
  Answer: String;
begin
  Answer := ExpandConstant('{tmp}\answer.txt');
  Result := Quiet(ExpandConstant('{cmd}'), '/d /s /c ""' + Folder + '\' + Name + '" ' + What
    + ' < nul > "' + Answer + '" 2>&1"');
  Said := '';
  if LoadStringFromFile(Answer, Output) then
    Said := Trim(String(Output));
end;

{ Ends the window, which would start the service again, then the service: it
  saves the index first. }
function StopRunning(const Folder, What: String; var Said: String): Boolean;
begin
  Quiet(ExpandConstant('{sys}\taskkill.exe'), '/f /im centersearch-tray.exe');
  Result := Ask(Folder, Programs, What, Said) = 0;
end;

{ Waits until a program that was closed has let go of its file. }
function IsFree(const FileName: String): Boolean;
var
  Times: Integer;
begin
  Result := not FileExists(FileName);
  for Times := 1 to 50 do
  begin
    if Result then
      Exit;
    { Nothing is written. }
    Result := SaveStringToFile(FileName, '', True);
    if not Result then
      Sleep(200);
  end;
end;

{ 1223: the question was closed without a yes. }
function CannotStart(const Code: Integer): String;
begin
  if Code = 1223 then
    Result := 'No administrator confirmed it. Try again.'
  else
    Result := SysErrorMessage(Code) + ' Try again.';
end;

{ Has an administrator confirm, then runs the access program. Why: what to
  tell when that was refused or failed. }
function ByAdministrator(const Folder, What: String; var Why: String): Boolean;
var
  Code: Integer;
begin
  Why := '';
  Code := -1;
  if not ShellExec('runas', Folder + '\' + Elevated, What, '', SW_HIDE, ewWaitUntilTerminated, Code) then
    Why := CannotStart(Code)
  else if Code <> 0 then
    Why := Format('An administrator confirmed it, but it failed (error %d). Try again.', [Code]);
  Result := Why = '';
  Log(Format('%s %s: %d', [Elevated, What, Code]));
end;

{ The security id of the account CenterSearch is installed for. }
function User(const Folder: String): String;
begin
  if Ask(Folder, Elevated, 'user', Result) <> 0 then
    Result := '';
end;

{ A CenterSearch installed for the whole computer. }
function OlderIsThere: Boolean;
begin
  Result := DirExists(ExpandConstant('{commonpf64}\CenterSearch'));
end;

{ The access service of this version is there already and runs. }
function AccessIsCurrent: Boolean;
var
  Version, Said: String;
begin
  Result := (Ask(ExpandConstant('{commonpf64}\CenterSearch Access'), Elevated, 'version', Version) = 0)
    and (Version = '{#Version}') and (Ask(ExpandConstant('{tmp}'), Elevated, 'runs', Said) = 0);
end;

function WantsAdministrator: Boolean;
begin
  Result := AdministratorRights.Checked;
end;

function Wanted: String;
begin
  if WantsAdministrator then
    Result := 'administrator-rights'
  else
    Result := 'user-rights';
end;

{ Whether the index goes with what is installed now. }
function IndexGoes: Boolean;
begin
  Result := OlderIsThere or Damaged or ((Present <> '') and (Present <> Wanted));
end;

{ A choice in bold with its meaning below; Top moves on to the next. }
function AddChoice(const Name, Means: String; var Top: Integer): TNewRadioButton;
var
  Text: TNewStaticText;
begin
  Result := TNewRadioButton.Create(RightsPage);
  Result.Parent := RightsPage.Surface;
  Result.Caption := Name;
  Result.Font.Style := [fsBold];
  Result.Top := Top;
  Result.Width := RightsPage.SurfaceWidth;
  Result.Height := ScaleY(17);
  Text := TNewStaticText.Create(RightsPage);
  Text.Parent := RightsPage.Surface;
  Text.AutoSize := False;
  Text.WordWrap := True;
  Text.Left := ScaleX(17);
  Text.Top := Top + Result.Height + ScaleY(2);
  Text.Width := RightsPage.SurfaceWidth - Text.Left;
  Text.Caption := Means;
  Text.AdjustHeight;
  Top := Text.Top + Text.Height + ScaleY(14);
end;

<event('InitializeWizard')>
procedure MakeRightsPage;
var
  Given: String;
  Top: Integer;
begin
  ExtractTemporaryFile(Programs);
  ExtractTemporaryFile(Elevated);
  ExtractTemporaryFile('vcruntime140.dll');
  Damaged := Ask(ExpandConstant('{tmp}'), Programs, 'choice', Present) <> 0;
  if Damaged then
    Present := '';
  RightsPage := CreateCustomPage(wpWelcome, 'Installation', 'How do you want to install CenterSearch?');
  Top := 0;
  AdministratorRights := AddChoice('Install with administrator rights',
    '(Finds all files on all drives by name, including other users'' files. Starts with the computer, so paired '
    + 'computers can search it even when nobody is signed in. An administrator must confirm the installation.)', Top);
  UserRights := AddChoice('Install with user rights',
    '(Finds only the files your account can open. Runs only while you are signed in, so paired computers can '
    + 'search it only then. No administrator needed.)', Top);
  Given := Lowercase(ExpandConstant('{param:RIGHTS}'));
  if (Given = 'administrator') or ((Given = '') and (Present = 'administrator-rights')) then
    AdministratorRights.Checked := True
  else if (Given = 'user') or ((Given = '') and (Present = 'user-rights')) then
    UserRights.Checked := True;
end;

<event('NextButtonClick')>
function CheckRights(CurPageID: Integer): Boolean;
begin
  Result := True;
  if CurPageID <> RightsPage.ID then
    Exit;
  if not (AdministratorRights.Checked or UserRights.Checked) then
  begin
    SuppressibleMsgBox('Choose one of the two.', mbError, MB_OK, IDOK);
    Result := False;
  end
  else if IndexGoes and (Lowercase(ExpandConstant('{param:DELETEINDEX}')) <> 'yes') then
    Result := SuppressibleMsgBox('This deletes your current index and its settings. Everything will be indexed '
      + 'again. Continue?', mbConfirmation, MB_YESNO or MB_DEFBUTTON2, IDNO) = IDYES;
end;
