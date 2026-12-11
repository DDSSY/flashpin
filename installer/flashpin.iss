#ifndef MyAppVersion
  #define MyAppVersion "1.0.0"
#endif

#ifndef DistDir
  #define DistDir "..\..\dist\flashpin"
#endif

#ifndef OutputDir
  #define OutputDir "..\..\dist\artifacts"
#endif

[Setup]
AppId={{8F6D5C1B-7E4A-4B61-A3C9-4E5F9B1C2D8E}}
AppName=FlashPin (闪贴)
AppVersion={#MyAppVersion}
AppVerName=闪贴 (FlashPin) v{#MyAppVersion}
AppPublisher=FlashPin
DefaultDirName={localappdata}\Programs\FlashPin
DefaultGroupName=FlashPin
PrivilegesRequired=lowest
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutputDir}
OutputBaseFilename=flashpin-v{#MyAppVersion}-win64-setup
SetupIconFile=..\crates\app\assets\flashpin.ico
UninstallDisplayIcon={app}\flashpin.exe
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=force
CloseApplicationsFilter=flashpin.exe
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "创建桌面快捷方式 (&D)"
Name: "autostart"; Description: "开机自动启动 闪贴 (FlashPin) (&A)"; Flags: unchecked

[Files]
Source: "{#DistDir}\flashpin.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#DistDir}\README.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#DistDir}\models\*"; DestDir: "{app}\models"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\FlashPin"; Filename: "{app}\flashpin.exe"; WorkingDir: "{app}"
Name: "{autodesktop}\FlashPin"; Filename: "{app}\flashpin.exe"; WorkingDir: "{app}"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "FlashPin"; ValueData: """{app}\flashpin.exe"""; Flags: uninsdeletevalue; Tasks: autostart

[Run]
Filename: "{app}\flashpin.exe"; Description: "立即启动 闪贴 (FlashPin)"; Flags: nowait postinstall skipifsilent
