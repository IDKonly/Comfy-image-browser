; ComfyView Two-Track Windows Installer Definition (Inno Setup 6)
;
; Tracks:
;   - Track="lightweight"  -> ComfyView-Setup.exe (~75 MB; uses on-demand GitHub bootstrap)
;   - Track="full-offline" -> ComfyView-Full-Offline-Setup.exe (pre-bundles ai-composer runtime + base_suite)
;
; Invoke via ISCC.exe:
;   ISCC.exe /DTrack=lightweight /DAppVersion=0.7.0 /DSourceDir=... /DOutputDir=... installer\comfyview.iss
;   ISCC.exe /DTrack=full-offline /DAppVersion=0.7.0 /DSourceDir=... /DOutputDir=... /DUseDiskSpanning=no installer\comfyview.iss

#ifndef Track
  #define Track "lightweight"
#endif

#ifndef AppVersion
  #define AppVersion "0.7.0"
#endif

#ifndef SourceDir
  #define SourceDir "..\dist\stage-lightweight"
#endif

#ifndef OutputDir
  #define OutputDir "..\dist\installers"
#endif

#ifndef UseDiskSpanning
  #define UseDiskSpanning "no"
#endif

#define AppName "ComfyView"
#define AppPublisher "ComfyView"
#define AppURL "https://github.com/IDKonly/Comfy-image-browser"
#define AppExeName "comfyview-gpui.exe"

#if Track == "full-offline"
  #define InstallerBaseName "ComfyView-Full-Offline-Setup"
  #define TrackDisplayName "ComfyView (Full Offline)"
  #define TrackCompression "lzma2/ultra64"
#else
  #define InstallerBaseName "ComfyView-Setup"
  #define TrackDisplayName "ComfyView"
  #define TrackCompression "lzma2/max"
#endif

[Setup]
; Stable AppId shared across both tracks so upgrades/reinstalls replace cleanly in place.
AppId={{8E92D6F1-5A34-4B7C-9D1A-2F4C8E71B903}
AppName={#TrackDisplayName}
AppVersion={#AppVersion}
AppVerName={#TrackDisplayName} {#AppVersion}
AppPublisher={#AppPublisher}
AppPublisherURL={#AppURL}
AppSupportURL={#AppURL}
AppUpdatesURL={#AppURL}

; Support BOTH non-UAC per-user install (%LOCALAPPDATA%\Programs\ComfyView)
; AND admin machine-wide install (C:\Program Files\ComfyView) via dialog/commandline override.
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog commandline
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes

ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible

OutputDir={#OutputDir}
OutputBaseFilename={#InstallerBaseName}
Compression={#TrackCompression}
SolidCompression=yes
LZMAUseSeparateProcess=yes
#if Track == "full-offline" && UseDiskSpanning == "yes"
DiskSpanning=yes
SlicesPerDisk=1
DiskSliceSize=1950000000
#endif

WizardStyle=modern
UninstallDisplayIcon={app}\{#AppExeName}
UninstallDisplayName={#TrackDisplayName} {#AppVersion}
ChangesEnvironment=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
; Core native executable + documentation (all paths resolved relative to current_exe() and %APPDATA%).
Source: "{#SourceDir}\{#AppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion
#if Track == "full-offline"
; Pre-bundled portable Python 3.12 + PyTorch runtime (with VC++ DLLs), Taste-Free base_suite,
; worker scripts, experiments modules, offline danbooru.csv, and manifest.json.
Source: "{#SourceDir}\ai-composer\*"; DestDir: "{app}\ai-composer"; Flags: ignoreversion recursesubdirs createallsubdirs
#endif

[Icons]
; Shortcuts intentionally do not depend on CWD; comfyview-gpui.exe anchors all lookups to current_exe() & %APPDATA%.
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExeName}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExeName}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#AppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(AppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
; Cleanly remove any transient install-dir caches while explicitly preserving %APPDATA%\com.kill9.comfyview
; (user settings, SQLite library DB, curated snapshots, and personalized LoRA checkpoints).
Type: filesandordirs; Name: "{app}\ai-composer"
