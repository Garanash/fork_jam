; fork_jam — установщик Windows (Inno Setup 6)
; Сборка: iscc installer\fork_jam.iss
; Результат: installer\output\fork_jam_setup_0.1.0.exe

#define AppName "fork_jam"
#define AppVersion "0.1.0"
#define AppPublisher "fork_jam"
#define AppURL "https://github.com/Garanash/fork_jam"

[Setup]
AppId={{F0RKJA10-4F2E-4A10-9B10-F0RKJAM00001}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher={#AppPublisher}
AppPublisherURL={#AppURL}
AppSupportURL={#AppURL}/issues
; Установка в профиль пользователя — права администратора не нужны
DefaultDirName={localappdata}\Programs\fork_jam
PrivilegesRequired=lowest
DefaultGroupName=fork_jam
OutputDir=output
OutputBaseFilename=fork_jam_setup_{#AppVersion}
SetupIconFile=..\assets\icon.ico
UninstallDisplayIcon={app}\icon.ico
WizardImageFile=wizard_image.bmp
WizardSmallImageFile=wizard_small.bmp
Compression=lzma2/ultra64
SolidCompression=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0

[Languages]
Name: "russian"; MessagesFile: "compiler:Languages\Russian.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Components]
Name: "client"; Description: "fork_jam — клиент (обязательно)"; Types: full compact custom; Flags: fixed
Name: "server"; Description: "fork_jam — сервер комнат (для своего сервера репетиций)"; Types: full

[Files]
Source: "..\target\release\fork_jam.exe"; DestDir: "{app}"; Components: client; Flags: ignoreversion
Source: "..\target\release\jam-server.exe"; DestDir: "{app}"; Components: server; Flags: ignoreversion
Source: "..\assets\icon.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\assets\logo.jpg"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion isreadme
Source: "..\docs\audio-interfaces.md"; DestDir: "{app}\docs"; Flags: ignoreversion

[Icons]
Name: "{group}\fork_jam"; Filename: "{app}\fork_jam.exe"; IconFilename: "{app}\icon.ico"
Name: "{group}\fork_jam — сервер"; Filename: "{app}\jam-server.exe"; Components: server
Name: "{group}\Удалить fork_jam"; Filename: "{uninstallexe}"
Name: "{userdesktop}\fork_jam"; Filename: "{app}\fork_jam.exe"; IconFilename: "{app}\icon.ico"; Tasks: desktopicon

[Tasks]
Name: "desktopicon"; Description: "Ярлык на рабочем столе"; GroupDescription: "Дополнительно:"

[Run]
Filename: "{app}\fork_jam.exe"; Description: "Запустить fork_jam"; Flags: nowait postinstall skipifsilent
