; TailClip for Windows installer (Inno Setup 6).
; Per-user install: no admin prompt, no firewall change (Tailscale's own
; "Tailscale-In" rule already allows inbound traffic on its adapter).
;   iscc /DAppVersion=0.4.0 /DSourceExe=..\..\desktop\target\release\TailClip.exe TailClip.iss
; Add /DArch=arm64 for Windows on ARM. Both share one AppId and folder, so on an ARM PC
; the arm64 installer replaces the x64 app, which runs there too but emulated.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef SourceExe
  #define SourceExe "..\..\desktop\target\release\TailClip.exe"
#endif
#ifndef Arch
  #define Arch "x64"
#endif
#if Arch == "arm64"
  #define RunsOn "arm64"
#else
  #define RunsOn "x64compatible"
#endif

[Setup]
AppId={{C7B9AB1C-1761-420C-A96D-1125F54E2A05}
AppName=TailClip
AppVersion={#AppVersion}
AppVerName=TailClip {#AppVersion}
AppPublisher=Bruno-Alumn
AppPublisherURL=https://github.com/Bruno-Alumn/TailClip
AppSupportURL=https://github.com/Bruno-Alumn/TailClip/issues
DefaultDirName={localappdata}\Programs\TailClip
DisableDirPage=yes
DisableProgramGroupPage=yes
DisableReadyPage=yes
PrivilegesRequired=lowest
OutputDir=..\..\dist
OutputBaseFilename=TailClip-Setup-{#AppVersion}-windows-{#Arch}
SetupIconFile=..\..\assets\icon\TailClip.ico
UninstallDisplayIcon={app}\TailClip.exe
UninstallDisplayName=TailClip
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed={#RunsOn}
ArchitecturesInstallIn64BitMode={#RunsOn}
; Updating: close the running app first, start it again afterwards.
CloseApplications=force
RestartApplications=no

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "TailClip.exe"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\TailClip"; Filename: "{app}\TailClip.exe"

[Run]
Filename: "{app}\TailClip.exe"; Description: "Open TailClip"; Flags: nowait postinstall

[UninstallRun]
Filename: "{cmd}"; Parameters: "/c taskkill /f /im TailClip.exe"; Flags: runhidden; RunOnceId: "StopTailClip"

[Registry]
; "Open at login" is the app's own setting; removed with the app.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "TailClip"; Flags: uninsdeletevalue dontcreatekey
