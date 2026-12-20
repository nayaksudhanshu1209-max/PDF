#define MyAppName "PDF"
#define MyAppVersion "0.1.0"
#define MyAppExeName "PDF.exe"
#define MyProgId "PDFViewer.Document"

[Setup]
AppId={{8E74A2C4-3B51-4F92-9A61-6D0E4C3A8B12}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
DefaultDirName={localappdata}\Programs\{#MyAppName}
DefaultGroupName={#MyAppName}
PrivilegesRequired=lowest
OutputDir=..\dist
OutputBaseFilename=PDF-setup-x64
SetupIconFile=..\assets\app_icon.ico
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ChangesAssociations=yes

[Files]
Source: "..\dist\portable\PDF.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\dist\portable\pdfium.dll"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; Flags: unchecked

[Registry]
; Register ProgID + custom PDF document icon (Resource index 1 = second icon in PDF.exe)
Root: HKCU; Subkey: "Software\Classes\{#MyProgId}"; ValueType: string; ValueName: ""; ValueData: "PDF Document"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\{#MyProgId}\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"",1"
Root: HKCU; Subkey: "Software\Classes\{#MyProgId}\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"" ""%1"""
Root: HKCU; Subkey: "Software\Classes\.pdf\OpenWithProgids"; ValueType: string; ValueName: "{#MyProgId}"; ValueData: ""; Flags: uninsdeletevalue
; Register with Windows 10/11 Default Apps
Root: HKCU; Subkey: "Software\PDF\Capabilities"; ValueType: string; ValueName: "ApplicationName"; ValueData: "PDF"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\PDF\Capabilities"; ValueType: string; ValueName: "ApplicationDescription"; ValueData: "Lightweight native PDF viewer"
Root: HKCU; Subkey: "Software\PDF\Capabilities\FileAssociations"; ValueType: string; ValueName: ".pdf"; ValueData: "{#MyProgId}"
Root: HKCU; Subkey: "Software\RegisteredApplications"; ValueType: string; ValueName: "PDF"; ValueData: "Software\PDF\Capabilities"; Flags: uninsdeletevalue

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "Launch PDF"; Flags: nowait postinstall skipifsilent