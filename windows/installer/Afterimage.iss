; Setup for the Windows app. It has the AppId of versions before 1.0.0, so it installs over them.
; From this folder, after signing Afterimage.exe:  ISCC.exe /DAppVersion=1.0.0 /DBin=..\dist\Afterimage.exe Afterimage.iss

#ifndef AppVersion
  #error Pass the version, e.g. /DAppVersion=1.0.0
#endif
#ifndef Bin
  #define Bin "..\dist\Afterimage.exe"
#endif

[Setup]
AppId={{5C82EE1B-8C86-4157-966F-0F973D4C317F}
AppName=Afterimage
AppVersion={#AppVersion}
AppVerName=Afterimage {#AppVersion}
AppPublisher=Afterimage
AppPublisherURL=https://github.com/browneie/Afterimage
AppSupportURL=https://github.com/browneie/Afterimage/issues
AppUpdatesURL=https://github.com/browneie/Afterimage/releases
VersionInfoVersion={#AppVersion}
; Installs for the current user, without asking for an administrator.
PrivilegesRequired=lowest
DefaultDirName={autopf}\Afterimage
; One page before installing: the welcome page, with the options on it. /DIR= still picks another folder.
DisableWelcomePage=no
DisableDirPage=yes
DisableProgramGroupPage=yes
DisableReadyPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.19041
OutputDir=..\dist
OutputBaseFilename=Afterimage-{#AppVersion}-Windows-x64-Setup
SetupIconFile=..\Assets\App.ico
UninstallDisplayIcon={app}\App.ico
UninstallDisplayName=Afterimage
WizardStyle=modern dark
WizardBackColor=#121216
WizardImageFile=..\Assets\Setup.png
WizardSmallImageFile=..\..\docs\icon.png
WizardSmallImageBackColor=none
Compression=lzma2/max
SolidCompression=yes
; Afterimage is closed by the code below, which lets a recording in progress finish saving.
CloseApplications=no

[Messages]
SetupWindowTitle=%1 Setup
WelcomeLabel1=Install Afterimage
FinishedHeadingLabel=You're ready
FinishedLabel=Press Ctrl+Alt+Z in a game to open Afterimage.
ClickFinish=Updates are offered when it starts.

[Files]
Source: "{#Bin}"; DestDir: "{app}"; DestName: "Afterimage.exe"; Flags: ignoreversion
Source: "..\Assets\App.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion

[InstallDelete]
Type: files; Name: "{app}\Rewind.exe"
Type: files; Name: "{autoprograms}\Rewind.lnk"
Type: files; Name: "{autodesktop}\Rewind.lnk"

[Icons]
Name: "{autoprograms}\Afterimage"; Filename: "{app}\Afterimage.exe"; IconFilename: "{app}\App.ico"
Name: "{autodesktop}\Afterimage"; Filename: "{app}\Afterimage.exe"; IconFilename: "{app}\App.ico"; Check: WantsDesktopShortcut

[Run]
Filename: "{app}\Afterimage.exe"; Description: "Open Afterimage now"; Flags: nowait postinstall skipifsilent
; Afterimage's updater runs Setup silently with /RELAUNCH=1 to get the new version opened afterwards.
Filename: "{app}\Afterimage.exe"; Flags: nowait runasoriginaluser; Check: Relaunch

[Code]
const
  RunKey = 'Software\Microsoft\Windows\CurrentVersion\Run';
  RunName = 'Afterimage';

var
  StartupBox, DesktopBox: TNewCheckBox;

function Relaunch(): Boolean;
begin
  Result := ExpandConstant('{param:RELAUNCH|0}') = '1';
end;

function RunningFrom(const Exe: String): Boolean;
var
  Locator, Service, Procs, Path: Variant;
  I: Integer;
begin
  Result := False;
  try
    Locator := CreateOleObject('WbemScripting.SWbemLocator');
    Service := Locator.ConnectServer('.', 'root\CIMV2');
    Procs := Service.ExecQuery('SELECT ExecutablePath FROM Win32_Process WHERE Name = ''' + ExtractFileName(Exe) + '''');
    for I := 0 to Procs.Count - 1 do
    begin
      Path := Procs.ItemIndex(I).ExecutablePath;
      if not VarIsNull(Path) and (CompareText(Path, Exe) = 0) then
        Result := True;
    end;
  except
  end;
end;

{ Asks the Afterimage installed at Exe to quit, like its own quit button, and waits for it. Copies of Afterimage
  elsewhere are left alone. }
function CloseApp(const Exe, Quit: String): Boolean;
var
  Code, I: Integer;
begin
  Result := True;
  if not RunningFrom(Exe) then
    Exit;
  Exec(Exe, Quit, '', SW_HIDE, ewWaitUntilTerminated, Code);
  for I := 1 to 80 do
  begin
    if not RunningFrom(Exe) then
      Exit;
    Sleep(250);
  end;
  Result := False;
end;

function StartsWithWindows(const Exe: String): Boolean;
var
  Value: String;
begin
  Result := RegQueryStringValue(HKCU, RunKey, ChangeFileExt(ExtractFileName(Exe), ''), Value) and (Pos(Uppercase(Exe), Uppercase(Value)) > 0);
end;

function WantsDesktopShortcut(): Boolean;
begin
  Result := DesktopBox.Checked;
end;

function AddOption(const Caption: String; Top: Integer; Checked: Boolean): TNewCheckBox;
begin
  Result := TNewCheckBox.Create(WizardForm);
  Result.Parent := WizardForm.WelcomePage;
  Result.Left := WizardForm.WelcomeLabel2.Left;
  Result.Top := Top;
  Result.Width := WizardForm.WelcomeLabel2.Width;
  Result.Height := ScaleY(22);
  Result.Caption := Caption;
  Result.Checked := Checked;
end;

{ The boxes start as things are now, not as they were ticked last time: "start with Windows" can also be changed in
  Afterimage, and a silent update has to leave both alone. }
procedure InitializeWizard();
var
  Intro: TNewStaticText;
  Top: Integer;
begin
  Intro := WizardForm.WelcomeLabel2;
  Intro.Caption := 'Save the last moments of any game.' + #13#10 + 'Installs just for you, no admin needed.';
  Intro.AdjustHeight;
  Top := Intro.Top + Intro.Height + ScaleY(16);
  StartupBox := AddOption('&Start with Windows', Top,
    StartsWithWindows(AddBackslash(WizardDirValue) + 'Afterimage.exe') or
    StartsWithWindows(AddBackslash(WizardDirValue) + 'Rewind.exe'));
  DesktopBox := AddOption('&Desktop shortcut', Top + ScaleY(26), 
    FileExists(ExpandConstant('{autodesktop}\Afterimage.lnk')) or FileExists(ExpandConstant('{autodesktop}\Rewind.lnk')));
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  if CurPageID = wpWelcome then
    WizardForm.NextButton.Caption := SetupMessage(msgButtonInstall);
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  Exe: String;
begin
  if CurStep <> ssPostInstall then
    Exit;
  Exe := ExpandConstant('{app}\Afterimage.exe');
  if StartupBox.Checked then
    RegWriteStringValue(HKCU, RunKey, RunName, '"' + Exe + '" --quiet')
  else if StartsWithWindows(Exe) then
    RegDeleteValue(HKCU, RunKey, RunName);
  if StartsWithWindows(ExpandConstant('{app}\Rewind.exe')) then
    RegDeleteValue(HKCU, RunKey, 'Rewind');
  if not DesktopBox.Checked then
    DeleteFile(ExpandConstant('{autodesktop}\Afterimage.lnk'));
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  if not (CloseApp(ExpandConstant('{app}\Afterimage.exe'), '--quit') and CloseApp(ExpandConstant('{app}\Rewind.exe'), '--action quit')) then
    Result := 'Afterimage is still running. Quit it with the button next to Settings in its overlay, then run Setup again.';
end;

function InitializeUninstall(): Boolean;
begin
  Result := CloseApp(ExpandConstant('{app}\Afterimage.exe'), '--quit');
  if not Result then
    SuppressibleMsgBox('Afterimage is still running. Quit it with the button next to Settings in its overlay, then try again.',
      mbError, MB_OK, IDOK);
end;

{ Settings and clips stay; only the "start with Windows" entry pointing at this copy goes. }
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if (CurUninstallStep = usPostUninstall) and StartsWithWindows(ExpandConstant('{app}\Afterimage.exe')) then
    RegDeleteValue(HKCU, RunKey, RunName);
end;
