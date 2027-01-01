; Installatieprogramma voor Windows (Inno Setup 6). Bouwen: iscc installer\windows.iss
; Installeert voor de huidige gebruiker, dus zonder beheerdersrechten.
#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif

[Setup]
AppId={{6E0B7B0C-52C5-4C1B-9E0F-3B1D7C9A41D2}
AppName=Holy Retro Grail
AppVersion={#AppVersion}
AppPublisher=DigiFalk
AppPublisherURL=https://github.com/DigiFalk/Emulator
VersionInfoVersion={#AppVersion}
VersionInfoCompany=DigiFalk
VersionInfoProductName=Holy Retro Grail
VersionInfoDescription=Installatie van Holy Retro Grail
DefaultDirName={localappdata}\Programs\Holy Retro Grail
DisableProgramGroupPage=yes
DisableDirPage=auto
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\target\installer
OutputBaseFilename=HolyRetroGrail-installer
SetupIconFile=..\assets\icon.ico
UninstallDisplayIcon={app}\icon.ico
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
; Een lopende versie wordt eerst netjes gesloten bij bijwerken.
CloseApplications=yes

[Languages]
Name: "nl"; MessagesFile: "compiler:Languages\Dutch.isl"
Name: "en"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktop"; Description: "{cm:CreateDesktopIcon}"

[Files]
Source: "..\target\release\emulator.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\assets\icon.ico"; DestDir: "{app}"; Flags: ignoreversion

[InstallDelete]
; Snelkoppelingen van voor de naamswijziging.
Type: files; Name: "{autoprograms}\Emulator.lnk"
Type: files; Name: "{autodesktop}\Emulator.lnk"

[Icons]
Name: "{autoprograms}\Holy Retro Grail"; Filename: "{app}\emulator.exe"; IconFilename: "{app}\icon.ico"
Name: "{autodesktop}\Holy Retro Grail"; Filename: "{app}\emulator.exe"; IconFilename: "{app}\icon.ico"; Tasks: desktop

[Run]
Filename: "{app}\emulator.exe"; Description: "{cm:LaunchProgram,Holy Retro Grail}"; Flags: nowait postinstall skipifsilent

; Games, BIOS, saves en instellingen staan buiten {app} en blijven bij verwijderen staan.
