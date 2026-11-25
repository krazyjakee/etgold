; ETGold Windows Installer (Inno Setup 6) — Issue #139
; Built by .gitea/workflows/release.yml and Authenticode-signed post-build.
;
; Compile with:
;   iscc /DAppVersion=1.0.0 /DStageDir=dist\etgold-windows-x86_64 dist\windows\etgold.iss

#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif
#ifndef StageDir
  #define StageDir "..\etgold-windows-x86_64"
#endif

[Setup]
AppId={{8E9A3F21-4B7C-4D9E-A512-ETGOLD000001}
AppName=ETGold
AppVersion={#AppVersion}
AppVerName=ETGold {#AppVersion}
AppPublisher=ETGold Contributors
AppPublisherURL=http://gitea.example.invalid:3030/krazyjakee/etgold
AppSupportURL=http://gitea.example.invalid:3030/krazyjakee/etgold/issues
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
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
ChangesAssociations=yes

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
