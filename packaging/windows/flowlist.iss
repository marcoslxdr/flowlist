; Flowlist for Windows: one installer carrying both native binaries.
;
; Build with scripts/package-windows.ps1, which stages the x64 and ARM64
; executables and passes the version in. Inno Setup 6.3 or newer is required
; for the arm64 architecture identifiers and the IsArm64 support function.

#ifndef Version
  #error Version must be passed by scripts/package-windows.ps1 (-DVersion=x.y.z); refusing to build an installer stamped 0.0.0
#endif
#ifndef SourceX64
  #define SourceX64 "..\..\dist\windows\stage\x64\flowlist.exe"
#endif
#ifndef SourceArm64
  #define SourceArm64 "..\..\dist\windows\stage\arm64\flowlist.exe"
#endif

#define AppName "Flowlist"
#define AppPublisher "Flowlist"
#define AppURL "https://github.com/Vulkan1125/flowlist"

[Setup]
AppId={{A1565B64-26E1-4617-8FAB-6CABD3E16E64}
AppName={#AppName}
AppVersion={#Version}
AppVerName={#AppName} {#Version}
AppPublisher={#AppPublisher}
AppPublisherURL={#AppURL}
AppSupportURL={#AppURL}/issues
AppUpdatesURL={#AppURL}/releases
DefaultDirName={localappdata}\Programs\Flowlist
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
OutputDir=..\..\dist
OutputBaseFilename=Flowlist-{#Version}-windows-setup
SetupIconFile=..\..\assets\icons\Flowlist.ico
UninstallDisplayIcon={app}\flowlist.exe
LicenseFile=..\..\LICENSE
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible arm64
ArchitecturesInstallIn64BitMode=x64compatible arm64
CloseApplications=yes
RestartApplications=no
UsePreviousAppDir=yes
VersionInfoProductName={#AppName}
VersionInfoDescription={#AppName} Setup

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[InstallDelete]
; Older installers created an optional Startup-folder shortcut. Startup is now
; owned by Settings > About through the HKCU Run key.
Type: files; Name: "{userstartup}\Flowlist.lnk"

[Files]
; IsArm64 reports the operating system, not the setup process, so an x64
; emulated setup still installs the native ARM64 build on Windows on ARM.
Source: "{#SourceX64}"; DestDir: "{app}"; Flags: ignoreversion; Check: not IsArm64
Source: "{#SourceArm64}"; DestDir: "{app}"; Flags: ignoreversion; Check: IsArm64

[Icons]
Name: "{userprograms}\{#AppName}"; Filename: "{app}\flowlist.exe"; AppUserModelID: "dev.flowlist.Flowlist"

[Registry]
; Toast notifications need a Start-menu shortcut carrying the AUMID. These
; values give the notification header the app name and icon as well.
Root: HKCU; Subkey: "Software\Classes\AppUserModelId\dev.flowlist.Flowlist"; ValueType: string; ValueName: "DisplayName"; ValueData: "{#AppName}"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\AppUserModelId\dev.flowlist.Flowlist"; ValueType: string; ValueName: "IconUri"; ValueData: "{app}\flowlist.exe"; Flags: uninsdeletekey

; Offer Flowlist in Explorer's "Open with" list for .eml messages. It is not
; forced as the default handler.
Root: HKCU; Subkey: "Software\Classes\Flowlist.Email"; ValueType: string; ValueName: ""; ValueData: "Flowlist email"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Flowlist.Email\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\flowlist.exe,0"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Flowlist.Email\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\flowlist.exe"" --open-email ""%1"""; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Applications\flowlist.exe"; ValueType: string; ValueName: "FriendlyAppName"; ValueData: "{#AppName}"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Applications\flowlist.exe\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\flowlist.exe"" --open-email ""%1"""; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Applications\flowlist.exe\SupportedTypes"; ValueType: string; ValueName: ".eml"; ValueData: ""; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\.eml\OpenWithProgids"; ValueType: string; ValueName: "Flowlist.Email"; ValueData: ""; Flags: uninsdeletevalue

[Run]
Filename: "{app}\flowlist.exe"; Description: "Launch {#AppName}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{cmd}"; Parameters: "/C reg delete ""HKCU\Software\Microsoft\Windows\CurrentVersion\Run"" /v Flowlist /f >nul 2>&1"; Flags: runhidden; RunOnceId: "RemoveFlowlistStartup"

[UninstallDelete]
Type: files; Name: "{userstartup}\Flowlist.lnk"
