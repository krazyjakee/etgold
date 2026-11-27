; ETGold Windows Installer (Inno Setup 6) — Issue #139
; Built by .github/workflows/release.yml (and the .gitea rehearsal pipeline) and
; Authenticode-signed post-build.
;
; Compile with:
;   iscc /DAppVersion=1.0.0 /DStageDir=dist\etgold-windows-x86_64 dist\windows\etgold.iss

#ifndef AppVersion
  #define AppVersion "0.1.3"
#endif
#ifndef StageDir
  #define StageDir "..\etgold-windows-x86_64"
#endif
; Canonical project URL (crates/etgold-update DEFAULT_REPOSITORY_URL).
#ifndef AppURL
  #define AppURL "https://github.com/krazyjakee/etgold"
#endif

[Setup]
AppId={{8E9A3F21-4B7C-4D9E-A512-ETGOLD000001}
AppName=ETGold
AppVersion={#AppVersion}
AppVerName=ETGold {#AppVersion}
AppPublisher=ETGold Contributors
AppPublisherURL={#AppURL}
AppSupportURL={#AppURL}/issues
AppUpdatesURL={#AppURL}/releases
DefaultDirName={autopf}\ETGold
DefaultGroupName=ETGold
AllowNoIcons=yes
LicenseFile=..\..\LICENSE
OutputDir=..\..\
OutputBaseFilename=etgold-windows-x86_64-setup
SetupIconFile=..\icons\etgold.ico
UninstallDisplayIcon={app}\etgold.exe
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=commandline dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
ChangesAssociations=yes
; The in-app updater (crates/etgold-update) runs this installer with
; /SP- /SILENT /SUPPRESSMSGBOXES /NORESTART /CLOSEAPPLICATIONS and /CURRENTUSER or /ALLUSERS
; after ETGold quits; the same AppId upgrades the existing install in place.
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "german"; MessagesFile: "compiler:Languages\German.isl"
Name: "french"; MessagesFile: "compiler:Languages\French.isl"
Name: "spanish"; MessagesFile: "compiler:Languages\Spanish.isl"
Name: "polish"; MessagesFile: "compiler:Languages\Polish.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "etprotocol"; Description: "Register et:// server link handler"; GroupDescription: "System Integration:"

[Files]
Source: "{#StageDir}\etgold.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\OFL.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\THIRD_PARTY_LICENSES.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\CHANGELOG.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\QUICKSTART.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\docs\manual.html"; DestDir: "{app}\docs"; Flags: ignoreversion

[Icons]
Name: "{group}\ETGold"; Filename: "{app}\etgold.exe"
Name: "{group}\Quick Start Guide"; Filename: "{app}\QUICKSTART.md"
Name: "{group}\ETGold Field Manual"; Filename: "{app}\docs\manual.html"
Name: "{group}\{cm:UninstallProgram,ETGold}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\ETGold"; Filename: "{app}\etgold.exe"; Tasks: desktopicon

[Registry]
; Register et://host[:port][/password] URL protocol handler
Root: HKA; Subkey: "Software\Classes\et"; ValueType: string; ValueName: ""; ValueData: "URL:Wolfenstein Enemy Territory Protocol"; Flags: uninsdeletekey; Tasks: etprotocol
Root: HKA; Subkey: "Software\Classes\et"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""; Tasks: etprotocol
Root: HKA; Subkey: "Software\Classes\et\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: """{app}\etgold.exe"",0"; Tasks: etprotocol
Root: HKA; Subkey: "Software\Classes\et\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\etgold.exe"" ""%1"""; Tasks: etprotocol

[Run]
Filename: "{app}\etgold.exe"; Description: "{cm:LaunchProgram,ETGold}"; Flags: nowait postinstall skipifsilent
; Relaunch ETGold after a silent in-app update.
Filename: "{app}\etgold.exe"; Flags: nowait postinstall runasoriginaluser skipifnotsilent
