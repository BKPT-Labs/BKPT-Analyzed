; SPDX-License-Identifier: GPL-3.0-or-later

#if Stable == "1"
#define AppTitle "BKPT-Analyzed-Studio"
#define AppFolder "BKPT-Analyzed-Studio"
#define ModelId "com.bkptlabs.AnalyzedStudio"
#else
#define AppTitle "BKPT-Analyzed-Studio Local Candidate"
#define AppFolder "BKPT-Analyzed-Studio-Candidate"
#define ModelId "com.bkptlabs.StudioZed.Candidate"
#endif

[Setup]
#if Stable == "1"
AppId={{B82E515D-49A4-49A0-A790-4D27AD6CC49F}
#else
AppId={{7119D1A8-CB27-438F-907D-9BE2E1BD1819}
#endif
AppName={#AppTitle}
AppVersion={#Version}
AppPublisher=BKPT, Inc.
VersionInfoCompany=BKPT, Inc.
VersionInfoCopyright=Copyright 2022-2025 Zed Industries, Inc. and contributors. BKPT changes copyright 2026 BKPT, Inc.
AppPublisherURL=https://bkptlabs.com/
DefaultDirName={localappdata}\Programs\{#AppFolder}
DefaultGroupName={#AppTitle}
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
OutputDir={#OutputDir}
OutputBaseFilename=BKPT-Analyzed-Studio-{#Version}-windows-x64{#PackageSuffix}
SetupIconFile={#SourceRoot}\crates\zed\resources\windows\bkpt-studio.ico
UninstallDisplayIcon={app}\bkpt-analyzed-studio.exe
InfoBeforeFile={#Payload}\licenses\COMPONENT-LICENSES.txt
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
WizardSmallImageFile={#SourceRoot}\crates\zed\resources\bkpt-app-icon.png
WizardImageFile=
DisableProgramGroupPage=yes
UsePreviousTasks=no
CloseApplications=no
RestartApplications=no
Uninstallable=yes
#if SignedBuild == "1"
SignTool=bkpt
SignedUninstaller=yes
#endif

[Types]
#if IncludeToolkit == "1"
Name: "full"; Description: "Editor and BKPT Toolkit"
#endif
Name: "editor"; Description: "Editor only"
Name: "custom"; Description: "Custom"; Flags: iscustom

[Components]
#if IncludeToolkit == "1"
Name: "editor"; Description: "BKPT Analyzed Studio editor"; Types: full editor custom; Flags: fixed
#else
Name: "editor"; Description: "BKPT Analyzed Studio editor"; Types: editor custom; Flags: fixed
#endif
#if IncludeToolkit == "1"
Name: "toolkit"; Description: "Separate proprietary BKPT Toolkit programs"; Types: full
#endif

#ifdef ViewAlyzerSetup
[Tasks]
Name: "viewalyzer"; Description: "Install ViewAlyzer {#ViewAlyzerVersion} for trace capture and replay (separate setup)"; GroupDescription: "Optional BKPT applications"; Flags: unchecked; Check: OfferViewAlyzer
#endif

[Files]
#ifdef ViewAlyzerSetup
Source: "{#ViewAlyzerSetup}"; DestDir: "{tmp}"; DestName: "ViewAlyzer-Setup.exe"; Tasks: viewalyzer; Flags: deleteafterinstall ignoreversion
#endif
Source: "{#Payload}\*"; DestDir: "{app}"; Excludes: "resources\bins\*"; Flags: ignoreversion recursesubdirs createallsubdirs; Components: editor
#if IncludeToolkit == "1"
Source: "{#Payload}\resources\bins\licenses\BKPT-TOOLS-EULA.txt"; Flags: dontcopy
Source: "{#Payload}\resources\bins\*"; DestDir: "{app}\resources\bins"; Flags: ignoreversion recursesubdirs createallsubdirs; Components: toolkit

Source: "{#ToolkitManifest}"; DestDir: "{app}"; Flags: ignoreversion; Components: toolkit
#endif

[Icons]
Name: "{group}\{#AppTitle}"; Filename: "{app}\bkpt-analyzed-studio.exe"; AppUserModelID: "{#ModelId}"
Name: "{group}\Component licenses"; Filename: "{app}\licenses\COMPONENT-LICENSES.txt"

[Registry]
#if IncludeToolkit == "1"
Root: HKCU; Subkey: "Software\BKPT\{#AppFolder}"; ValueType: string; ValueName: "ToolkitAcceptedTerms"; ValueData: "1.0"; Components: toolkit; Flags: uninsdeletevalue uninsdeletekeyifempty
#endif
Root: HKCU; Subkey: "Software\BKPT\{#AppFolder}"; ValueType: none; ValueName: "ToolkitAcceptedTerms"; Flags: deletevalue dontcreatekey; Check: RemoveToolkitRecord

[Code]
var
  PreviousToolkit: TArrayOfString;
#if IncludeToolkit == "1"
  TermsPage: TWizardPage;
  AcceptToolkit, SkipToolkit: TNewRadioButton;

procedure InitializeWizard;
var
  Notice: TNewMemo;
  Terms: TArrayOfString;
  I: Integer;
begin
  if WizardSilent then Exit;
  TermsPage := CreateCustomPage(wpSelectComponents, 'BKPT Toolkit license agreement',
    'These terms apply to Toolkit only. You can install the editor without Toolkit.');
  ExtractTemporaryFile('BKPT-TOOLS-EULA.txt');
  if not LoadStringsFromFile(ExpandConstant('{tmp}\BKPT-TOOLS-EULA.txt'), Terms) or
     (GetArrayLength(Terms) = 0) then RaiseException('Cannot read the Toolkit agreement.');
  Notice := TNewMemo.Create(TermsPage);
  Notice.Parent := TermsPage.Surface;
  Notice.Width := TermsPage.SurfaceWidth;
  Notice.Height := TermsPage.SurfaceHeight - ScaleY(54);
  Notice.ReadOnly := True;
  Notice.ScrollBars := ssVertical;
  Notice.WordWrap := True;
  for I := 0 to GetArrayLength(Terms) - 1 do Notice.Lines.Add(Terms[I]);
  AcceptToolkit := TNewRadioButton.Create(TermsPage);
  AcceptToolkit.Parent := TermsPage.Surface;
  AcceptToolkit.SetBounds(0, Notice.Height + ScaleY(6), Notice.Width, ScaleY(20));
  AcceptToolkit.Caption := 'I &agree to the terms for BKPT Toolkit';
  SkipToolkit := TNewRadioButton.Create(TermsPage);
  SkipToolkit.Parent := TermsPage.Surface;
  SkipToolkit.SetBounds(0, Notice.Height + ScaleY(30), Notice.Width, ScaleY(20));
  SkipToolkit.Caption := '&Skip Toolkit and continue with the editor';
end;

function ShouldSkipPage(PageID: Integer): Boolean;
begin
  Result := False;
  if WizardSilent then Exit;
  if PageID = TermsPage.ID then Result := not WizardIsComponentSelected('toolkit');
end;

function NextButtonClick(PageID: Integer): Boolean;
begin
  Result := True;
  if WizardSilent then Exit;
  if PageID = wpSelectComponents then begin
    AcceptToolkit.Checked := False;
    SkipToolkit.Checked := False;
  end;
  if PageID <> TermsPage.ID then Exit;
  if SkipToolkit.Checked then
    WizardSelectComponents('editor,!toolkit')
  else if not AcceptToolkit.Checked then begin
    MsgBox('Choose whether to accept the Toolkit terms or skip Toolkit.', mbInformation, MB_OK);
    Result := False;
  end;
end;

function ToolkitAccepted: Boolean;
begin
  if WizardSilent then
    Result := ExpandConstant('{param:AcceptToolkitEula|}') = '1.0'
  else
    Result := AcceptToolkit.Checked;
end;
#endif

function RemoveToolkitRecord: Boolean;
begin
#if IncludeToolkit == "1"
  Result := not WizardIsComponentSelected('toolkit');
#else
  Result := True;
#endif
end;

function AttributesOf(Name: String): LongWord;
  external 'GetFileAttributesW@kernel32.dll stdcall';

function SafeToolkitFile(Name: String): Boolean;
var
  I: Integer;
begin
  Result := False;
  if Pos('licenses\', Name) = 1 then
    Delete(Name, 1, Length('licenses\'));
  if (Name = '') or (Copy(Name, 1, 1) = '.') then Exit;
  for I := 1 to Length(Name) do
    if Pos(Name[I], 'abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_.-') = 0 then Exit;
  Result := True;
end;

function StillInstalled(Name: String; const Entries: TArrayOfString): Boolean;
var
  I: Integer;
begin
  Result := True;
  for I := 0 to GetArrayLength(Entries) - 1 do
    if CompareText(Copy(Entries[I], 67, MaxInt), Name) = 0 then Exit;
  Result := False;
end;

function ManagedToolkitFile(Name: String): String;
var
  Root: String;
begin
  Result := '';
  if not SafeToolkitFile(Name) then Exit;
  Root := ExpandConstant('{app}\resources\bins\');
  if ((AttributesOf(ExpandConstant('{app}\resources')) and $400) <> 0) or
     ((AttributesOf(Root) and $400) <> 0) then Exit;
  if (Pos('licenses\', Name) = 1) and ((AttributesOf(Root + 'licenses') and $400) <> 0) then Exit;
  if (AttributesOf(Root + Name) and $410) = 0 then Result := Root + Name;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Manifest, FileName: String;
  I: Integer;
  Stream: TFileStream;
begin
  Result := '';
#if IncludeToolkit == "1"
  if WizardIsComponentSelected('toolkit') and not ToolkitAccepted then begin
    Result := 'Toolkit requires acceptance of its license. Select editor only or specify /AcceptToolkitEula=1.0 for silent setup.';
    Exit;
  end;
#endif
#ifdef ViewAlyzerSetup
  if WizardSilent and WizardIsTaskSelected('viewalyzer') and
     (ExpandConstant('{param:AcceptViewAlyzerEula|}') <> '1.0') then begin
    Result := 'Silent ViewAlyzer setup requires /AcceptViewAlyzerEula=1.0.';
    Exit;
  end;
#endif
  Manifest := ExpandConstant('{app}\TOOLKIT-SHA256SUMS');
  if not FileExists(Manifest) then Exit;
  if not LoadStringsFromFile(Manifest, PreviousToolkit) then begin
    Result := 'Cannot read the installed Toolkit inventory.';
    Exit;
  end;
  { Check for running tools before replacing the inventory or deleting any old files. }
  for I := 0 to GetArrayLength(PreviousToolkit) - 1 do begin
    FileName := ManagedToolkitFile(Copy(PreviousToolkit[I], 67, MaxInt));
    if FileName = '' then Continue;
    try
      Stream := TFileStream.Create(FileName, fmOpenReadWrite or fmShareExclusive);
      Stream.Free;
    except
      Result := 'Close the program using ' + FileName + ' and retry.';
      Exit;
    end;
  end;
end;

#ifdef ViewAlyzerSetup
const
  { ViewAlyzer.iss has two literal closing braces in its AppId. }
  Registration = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{8F2A3B4C-7E91-4D62-9A8F-1B3C5D7E2F11}}_is1';

function OfferViewAlyzer: Boolean;
begin
  Result := not RegKeyExists(HKCU64, Registration) and not RegKeyExists(HKLM64, Registration);
end;

procedure InstallViewAlyzer;
var
  Code: Integer;
  Params, Cli: String;
begin
  if not WizardIsTaskSelected('viewalyzer') or not OfferViewAlyzer then Exit;
  Code := -1;
  Params := '/CURRENTUSER /NORESTART';
  if WizardSilent then
    Params := Params + ' /VERYSILENT /SUPPRESSMSGBOXES /NOICONS /TASKS="" /AcceptViewAlyzerEula=1.0';
  if ExecAsOriginalUser(ExpandConstant('{tmp}\ViewAlyzer-Setup.exe'), Params, '', SW_SHOWNORMAL,
          ewWaitUntilTerminated, Code) and (Code = 0) then begin
    if RegQueryStringValue(HKCU64, 'Software\BKPT\ViewAlyzer', 'InspectionCli{#ViewAlyzerProtocol}', Cli) and
        FileExists(Cli) and (CompareText(GetSHA256OfFile(Cli), '{#ViewAlyzerCliHash}') = 0) then begin
      Log('ViewAlyzer installed and verified.');
      Exit;
    end;
  end;
  Log(Format('ViewAlyzer setup did not complete or verify (code %d).', [Code]));
  SuppressibleMsgBox('Studio is installed. ViewAlyzer setup was canceled or could not be verified. ' +
    'Install ViewAlyzer separately or choose its executable in Setup > Tools.', mbInformation, MB_OK, IDOK);
end;
#endif

procedure FinishToolkit;
var
  Root, Manifest, Name, FileName: String;
  CurrentToolkit: TArrayOfString;
  I: Integer;
  InstallingToolkit: Boolean;
begin
  if GetArrayLength(PreviousToolkit) = 0 then Exit;
  Manifest := ExpandConstant('{app}\TOOLKIT-SHA256SUMS');
#if IncludeToolkit == "1"
  InstallingToolkit := WizardIsComponentSelected('toolkit');
#else
  InstallingToolkit := False;
#endif
  if InstallingToolkit and not LoadStringsFromFile(Manifest, CurrentToolkit) then
    RaiseException('Cannot read the new Toolkit inventory.');
  Root := ExpandConstant('{app}\resources\bins\');
  for I := 0 to GetArrayLength(PreviousToolkit) - 1 do begin
    Name := Copy(PreviousToolkit[I], 67, MaxInt);
    if StillInstalled(Name, CurrentToolkit) then Continue;
    FileName := ManagedToolkitFile(Name);
    if FileName = '' then Continue;
    if CompareText(GetSHA256OfFile(FileName), Copy(PreviousToolkit[I], 1, 64)) = 0 then
      if not DeleteFile(FileName) then RaiseException('Close the program using ' + FileName);
  end;
  if not InstallingToolkit then begin
    if not DeleteFile(Manifest) then RaiseException('Cannot remove the previous Toolkit inventory.');
    RemoveDir(Root + 'licenses');
    RemoveDir(Root);
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep <> ssPostInstall then Exit;
  FinishToolkit;
#ifdef ViewAlyzerSetup
  InstallViewAlyzer;
#endif
end;
