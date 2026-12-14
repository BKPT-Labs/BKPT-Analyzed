; SPDX-License-Identifier: GPL-3.0-or-later

[Setup]
AppId={{7119D1A8-CB27-438F-907D-9BE2E1BD1819}
AppName=BKPT-Analyzed-Studio Local Candidate
AppVersion={#Version}
AppPublisher=BKPT, Inc.
VersionInfoCompany=BKPT, Inc.
VersionInfoCopyright=Copyright 2022-2025 Zed Industries, Inc. and contributors. BKPT changes copyright 2026 BKPT, Inc.
AppPublisherURL=https://bkptlabs.com/
DefaultDirName={localappdata}\Programs\BKPT-Analyzed-Studio-Candidate
DefaultGroupName=BKPT-Analyzed-Studio Local Candidate
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
OutputDir={#OutputDir}
OutputBaseFilename=BKPT-Analyzed-Studio-{#Version}-windows-x64{#SigningSuffix}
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
#if SigningSuffix == ""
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
#endif

[Icons]
Name: "{group}\BKPT-Analyzed-Studio Local Candidate"; Filename: "{app}\bkpt-analyzed-studio.exe"; AppUserModelID: "com.bkptlabs.StudioZed.Candidate"
Name: "{group}\Component licenses"; Filename: "{app}\COMPONENT-LICENSES.txt"
