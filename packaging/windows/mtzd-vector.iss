; Windows installer (Inno Setup 6). Built by CI:
;   iscc /DAppVersion=0.1.0 /DBuild=abc1234 /DExe=path\to\mtzd-vector.exe
;        /DOutput=mtzd-vector-abc1234-windows-x86_64-setup packaging\windows\mtzd-vector.iss
;
; Installs per user (no admin prompt) into %LOCALAPPDATA%\Programs\mtzdVector,
; which the auto-updater can write to, makes mtzdVector the default app for
; .mvec and offers it under "Open with" for the other formats it reads.
; Explorer thumbnails: the exe carries the handler (crates/thumbs-win) and
; registers it for the user (src/platform/thumbs_win.rs), here and on every
; start, so auto-updates keep it current. Uninstall removes it.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef Build
  #define Build "local"
#endif
#ifndef Exe
  #define Exe "..\..\target\release\mtzd-vector.exe"
#endif
#ifndef Output
  #define Output "mtzd-vector-setup"
#endif
#define ProgId "mtzdVector.Document"
#define ExeName "mtzd-vector.exe"
; crates/thumbs-win/src/lib.rs CLSID, and Explorer's thumbnail handler slot.
#define ThumbsClsid "{{2710E8BF-394D-46A2-A573-D96BEB7C17EF}"
#define ThumbnailSlot "{{E357FCCD-A995-4576-B01F-234630154E96}"

[Setup]
; Never change: it identifies the installation for upgrades and uninstall.
AppId={{6F3C2A9E-4B1D-4E7A-9C55-8D2E1F0B7A31}
AppName=mtzdVector
AppVersion={#AppVersion} ({#Build})
AppVerName=mtzdVector
AppPublisher=mtzd
AppPublisherURL=https://github.com/MT-ZD/mtzdVector
AppUpdatesURL=https://github.com/MT-ZD/mtzdVector/releases
VersionInfoVersion={#AppVersion}
DefaultDirName={autopf}\mtzdVector
DefaultGroupName=mtzdVector
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
ChangesAssociations=yes
CloseApplications=yes
RestartApplications=no
SetupIconFile=mtzd-vector.ico
UninstallDisplayIcon={app}\{#ExeName}
UninstallDisplayName=mtzdVector
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
OutputDir=.
OutputBaseFilename={#Output}

[Tasks]
Name: desktopicon; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#Exe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[InstallDelete]
; Left by the auto-updater's exe swap.
Type: files; Name: "{app}\{#ExeName}.old"
Type: files; Name: "{app}\{#ExeName}.new"

[UninstallDelete]
Type: files; Name: "{app}\{#ExeName}.old"
Type: files; Name: "{app}\{#ExeName}.new"
; The thumbnail handler the app put there (left if Explorer has it loaded).
Type: filesandordirs; Name: "{localappdata}\mtzdVector\thumbnails"

[Icons]
Name: "{autoprograms}\mtzdVector"; Filename: "{app}\{#ExeName}"
Name: "{autodesktop}\mtzdVector"; Filename: "{app}\{#ExeName}"; Tasks: desktopicon

[Registry]
; .mvec documents open in mtzdVector.
Root: HKA; Subkey: "Software\Classes\.mvec"; ValueType: string; ValueName: ""; ValueData: "{#ProgId}"; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\.mvec"; ValueType: string; ValueName: "Content Type"; ValueData: "application/x-mtzdvector"; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\.mvec\OpenWithProgids"; ValueType: string; ValueName: "{#ProgId}"; ValueData: ""; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\{#ProgId}"; ValueType: string; ValueName: ""; ValueData: "mtzdVector document"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\{#ProgId}\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: """{app}\{#ExeName}"",0"
Root: HKA; Subkey: "Software\Classes\{#ProgId}\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#ExeName}"" ""%1"""
; Thumbnails in Explorer: registered by the app (see [Run]), removed here.
Root: HKCU; Subkey: "Software\Classes\CLSID\{#ThumbsClsid}"; Flags: uninsdeletekey dontcreatekey
Root: HKCU; Subkey: "Software\Classes\.mvec\ShellEx\{#ThumbnailSlot}"; Flags: uninsdeletekey dontcreatekey
; "Open with" for the other formats it reads, without taking them over.
Root: HKA; Subkey: "Software\Classes\Applications\{#ExeName}"; ValueType: string; ValueName: "FriendlyAppName"; ValueData: "mtzdVector"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\Applications\{#ExeName}\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: """{app}\{#ExeName}"",0"
Root: HKA; Subkey: "Software\Classes\Applications\{#ExeName}\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#ExeName}"" ""%1"""
Root: HKA; Subkey: "Software\Classes\Applications\{#ExeName}\SupportedTypes"; ValueType: string; ValueName: ".mvec"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\{#ExeName}\SupportedTypes"; ValueType: string; ValueName: ".svg"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\{#ExeName}\SupportedTypes"; ValueType: string; ValueName: ".svgz"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\{#ExeName}\SupportedTypes"; ValueType: string; ValueName: ".pdf"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\{#ExeName}\SupportedTypes"; ValueType: string; ValueName: ".ai"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\{#ExeName}\SupportedTypes"; ValueType: string; ValueName: ".eps"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\{#ExeName}\SupportedTypes"; ValueType: string; ValueName: ".lottie"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\.svg\OpenWithProgids"; ValueType: string; ValueName: "{#ProgId}"; ValueData: ""; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\.svgz\OpenWithProgids"; ValueType: string; ValueName: "{#ProgId}"; ValueData: ""; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\.ai\OpenWithProgids"; ValueType: string; ValueName: "{#ProgId}"; ValueData: ""; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\.eps\OpenWithProgids"; ValueType: string; ValueName: "{#ProgId}"; ValueData: ""; Flags: uninsdeletevalue

[Run]
Filename: "{app}\{#ExeName}"; Parameters: "--install-desktop"; Flags: runhidden waituntilterminated
Filename: "{app}\{#ExeName}"; Description: "{cm:LaunchProgram,mtzdVector}"; Flags: nowait postinstall skipifsilent
