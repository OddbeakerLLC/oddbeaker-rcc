; RCC per-user Windows installer (Inno Setup 6).
;
; Built by .github/workflows/release.yml on windows-latest (ISCC) with the
; version passed as /DAppVersion=x.y.z; rcc-app.exe is expected next to this
; script (the release job copies it from the cargo build dir first).
;
; Per-user by design (operator decision, 2026-12-31):
;   - installs to %LOCALAPPDATA%\RCC, no admin rights, no elevation
;   - autostart ON by default via the HKCU Run key (the app's "Launch at
;     login" toggle edits the same key afterwards)
;   - unsigned v1: Windows SmartScreen will warn on first run; documented in
;     docs/SECURITY.md and the release notes.

#define AppName "RCC"
#define AppId "com.oddbeaker.rcc"
#define RunKey "Software\Microsoft\Windows\CurrentVersion\Run"
#ifndef AppVersion
#define AppVersion "0.0.0-dev"
#endif

[Setup]
AppId={#AppId}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher=Oddbeaker LLC
AppPublisherURL=https://github.com/OddbeakerLLC/oddbeaker-rcc
; Per-user install: lowest privileges, user-writable directory.
PrivilegesRequired=lowest
DefaultDirName={localappdata}\RCC
DisableProgramGroupPage=yes
; Detect a running RCC (the app holds this mutex) and ask the user to close
; it before upgrading/uninstalling.
AppMutex=RCC-App-Mutex
CloseApplications=no
UninstallFilesDir={localappdata}\RCC\unins
SetupIconFile=rcc.ico
WizardStyle=modern
Compression=lzma2
SolidCompression=yes
OutputDir=Output
OutputBaseFilename=RCC-{#AppVersion}-x64-setup
ArchitecturesInstallIn64BitMode=x64compatible

[Tasks]
Name: "autostart"; Description: "Start RCC automatically when you log in"; GroupDescription: "Startup:"; Flags: checkedonce
Name: "desktopicon"; Description: "Create a &desktop shortcut"; GroupDescription: "Shortcuts:"; Flags: unchecked

[Files]
Source: "rcc-app.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\RCC"; Filename: "{app}\rcc-app.exe"; Comment: "RCC — Remote Computer Control"
Name: "{autodesktop}\RCC"; Filename: "{app}\rcc-app.exe"; Tasks: desktopicon

[Registry]
; Autostart ON by default (operator decision): per-user HKCU Run key, no
; admin rights. uninsdeletevalue cleans it up even if the app later rewrote
; or removed the value.
Root: HKCU; Subkey: "{#RunKey}"; ValueType: string; ValueName: "{#AppName}"; ValueData: """{app}\rcc-app.exe"""; Tasks: autostart; Flags: uninsdeletevalue

[Run]
Filename: "{app}\rcc-app.exe"; Description: "Launch RCC"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
; none — the app data dir (%APPDATA%\rcc: token, audit log, handoff bundle)
; is deliberately kept on uninstall so a reinstall keeps the pairing token.
