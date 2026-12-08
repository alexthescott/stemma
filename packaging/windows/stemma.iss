; The Windows installer, built by .github/workflows/release.yml with Inno Setup 6 or 7:
;
;   iscc /DAppVersion=0.0.1 /DArch=x86_64 /DPayload=<folder> /DOutDir=<folder> packaging\windows\stemma.iss
;
; <Payload> holds stemma.exe, ffmpeg.exe, ffprobe.exe and the license files. It installs for the
; person running it only (no administrator), into the folder `stemma install` uses, so opening
; Stemma afterwards finds itself already in place. Unsigned: SmartScreen asks once (the README's
; "Installing an unsigned app" says what to press). To build it on this computer, run
; packaging\windows\make-installer.ps1 (docs/windows.md).

#ifndef AppVersion
  #error Pass /DAppVersion=<version>
#endif
#ifndef Arch
  #define Arch "x86_64"
#endif

; 0.2.0-rc1 -> 0.2.0.0, for the setup program's own Details tab.
#define Numeric Copy(AppVersion, 1, Pos("-", AppVersion + "-") - 1) + ".0"

[Setup]
AppId={{6F0E7C1A-3B2D-4E8F-9A51-7C2B5D0E4A93}
AppName=Stemma
AppVersion={#AppVersion}
AppVerName=Stemma {#AppVersion}
AppPublisher=Stemma
AppCopyright=AGPL-3.0-only
AppPublisherURL=https://github.com/alexthescott/stemma
AppSupportURL=https://github.com/alexthescott/stemma/issues
VersionInfoVersion={#Numeric}
VersionInfoProductName=Stemma
VersionInfoDescription=Stemma setup
LicenseFile={#Payload}\LICENSE.txt
MinVersion=10.0
DefaultDirName={localappdata}\Programs\stemma
DisableDirPage=yes
DisableProgramGroupPage=yes
DisableReadyPage=yes
PrivilegesRequired=lowest
OutputDir={#OutDir}
OutputBaseFilename=stemma-{#AppVersion}-windows-{#Arch}-setup
SetupIconFile=stemma.ico
UninstallDisplayIcon={app}\stemma.ico
UninstallDisplayName=Stemma
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
#if Arch == "aarch64"
ArchitecturesAllowed=arm64
ArchitecturesInstallIn64BitMode=arm64
#else
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
#endif

[Files]
Source: "{#Payload}\stemma.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Payload}\ffmpeg.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Payload}\ffprobe.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Payload}\*.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "stemma.ico"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
; `launch` starts Stemma (installing its background parts on first use) and opens its page.
; The AppUserModelID gives the tray's notifications Stemma's name and icon.
Name: "{userprograms}\Stemma"; Filename: "{app}\stemma.exe"; Parameters: "launch"; \
  IconFilename: "{app}\stemma.ico"; AppUserModelID: "app.stemma"; Flags: runminimized

[Run]
Filename: "{app}\stemma.exe"; Parameters: "launch"; Description: "Open Stemma"; \
  Flags: postinstall nowait runminimized skipifsilent

[UninstallRun]
; Stops and removes the background parts and Stemma's settings, cache and logs. Never a store.
Filename: "{app}\stemma.exe"; Parameters: "uninstall --all --yes"; RunOnceId: "StemmaUninstall"; \
  Flags: runhidden waituntilterminated

[Code]
// A running Stemma holds stemma.exe open; stop it first, so the new files can go in. Opening
// Stemma afterwards starts the new one with the same settings.
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code: Integer;
begin
  Result := '';
  if FileExists(ExpandConstant('{app}\stemma.exe')) then
    Exec(ExpandConstant('{app}\stemma.exe'), 'uninstall', '', SW_HIDE, ewWaitUntilTerminated, Code);
end;
