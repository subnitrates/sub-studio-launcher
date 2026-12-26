; Inno Setup script for Sub Studio Launcher (per-user install, no admin UAC required)
#ifndef MyAppVersion
  #define MyAppVersion "0.2.0"
#endif

[Setup]
AppId={{8C9E5A12-3D4B-4F8A-9E6C-2B7D1A4F8E90}
AppName=Sub Studio Launcher
AppVersion={#MyAppVersion}
AppPublisher=Sub Studio
DefaultDirName={localappdata}\SubStudioLauncher
DefaultGroupName=Sub Studio Launcher
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
OutputDir=..\dist
OutputBaseFilename=SubStudioLauncher-Setup
SetupIconFile=..\assets\sub-studio-logo.ico
UninstallDisplayIcon={app}\SubStudioLauncher.exe
Compression=lzma
SolidCompression=yes
WizardStyle=modern

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Additional shortcuts:"

[Files]
Source: "..\dist\sub-studio-launcher-win64.exe"; DestDir: "{app}"; DestName: "SubStudioLauncher.exe"; Flags: ignoreversion

[Icons]
Name: "{group}\Sub Studio Launcher"; Filename: "{app}\SubStudioLauncher.exe"
Name: "{autodesktop}\Sub Studio Launcher"; Filename: "{app}\SubStudioLauncher.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\SubStudioLauncher.exe"; Description: "Launch Sub Studio Launcher"; Flags: nowait postinstall skipifsilent
