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
InfoBeforeFile={#Payload}\COMPONENT-LICENSES.txt
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
WizardSmallImageFile={#SourceRoot}\crates\zed\resources\bkpt-app-icon.png
WizardImageFile=
DisableProgramGroupPage=yes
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
Name: "editor"; Description: "BKPT Studio editor"; Types: full editor custom; Flags: fixed
#else
Name: "editor"; Description: "BKPT Studio editor"; Types: editor custom; Flags: fixed
#endif
#if IncludeToolkit == "1"
Name: "toolkit"; Description: "Separate proprietary BKPT Toolkit programs"; Types: full
#endif

[Files]
Source: "{#Payload}\*"; DestDir: "{app}"; Excludes: "resources\bins\*"; Flags: ignoreversion recursesubdirs createallsubdirs; Components: editor
#if IncludeToolkit == "1"
Source: "{#Payload}\resources\bins\*"; DestDir: "{app}\resources\bins"; Flags: ignoreversion recursesubdirs createallsubdirs; Components: toolkit

Source: "{#ToolkitManifest}"; DestDir: "{app}"; Flags: ignoreversion; Components: toolkit
#endif

[Icons]
Name: "{group}\{#AppTitle}"; Filename: "{app}\bkpt-analyzed-studio.exe"; AppUserModelID: "{#ModelId}"
Name: "{group}\Component licenses"; Filename: "{app}\COMPONENT-LICENSES.txt"

[Code]
var
  PreviousToolkit: TArrayOfString;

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

procedure CurStepChanged(CurStep: TSetupStep);
var
  Root, Manifest, Name, FileName: String;
  CurrentToolkit: TArrayOfString;
  I: Integer;
  InstallingToolkit: Boolean;
begin
  if (CurStep <> ssPostInstall) or (GetArrayLength(PreviousToolkit) = 0) then Exit;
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
