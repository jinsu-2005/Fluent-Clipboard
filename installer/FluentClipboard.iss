#define MyAppName "Fluent Clipboard"
#ifndef MyAppVersion
  #define MyAppVersion "1.0.1"
#endif
#ifndef StageDir
  #define StageDir "..\target\release"
#endif
#define MyAppPublisher "Jinsu J"
#define MyAppURL "https://jinsu-2005.github.io/Fluent-Clipboard/"
#define MyAppSupportURL "https://github.com/jinsu-2005/Fluent-Clipboard/issues"
#define MyAppUpdatesURL "https://github.com/jinsu-2005/Fluent-Clipboard/releases"
#define MyAppExeName "fluent-clipboard.exe"
#define MyUiExeName "fluent-clipboard-ui.exe"

[Setup]
AppId={{9A3E5C12-7D84-4B19-9F60-2E4C8A1B7701}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppSupportURL}
AppUpdatesURL={#MyAppUpdatesURL}
DefaultDirName={localappdata}\Programs\FluentClipboard
DisableProgramGroupPage=yes
LicenseFile=LICENSE_INSTALLER.txt
OutputDir=..\dist
OutputBaseFilename=FluentClipboard-Setup-{#MyAppVersion}
SetupIconFile=..\assets\fluent-clipboard.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName}
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
Compression=lzma2/normal
SolidCompression=no
VersionInfoCompany={#MyAppPublisher}
VersionInfoDescription={#MyAppName} - Lightweight Windows 11 Clipboard Manager
VersionInfoTextVersion={#MyAppVersion}.0
VersionInfoVersion={#MyAppVersion}.0
VersionInfoProductName={#MyAppName}
VersionInfoProductVersion={#MyAppVersion}.0
VersionInfoOriginalFileName=FluentClipboard-Setup-{#MyAppVersion}.exe
WizardStyle=modern
CloseApplications=yes
CloseApplicationsFilter={#MyAppExeName},{#MyUiExeName}
RestartApplications=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Dirs]
Name: "{app}"; Permissions: users-modify

[Tasks]
Name: "startmenuicon"; Description: "Create Start Menu shortcut"; GroupDescription: "{cm:AdditionalIcons}"
Name: "desktopicon"; Description: "Create Desktop shortcut"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "startup"; Description: "Start Fluent Clipboard automatically with Windows"; GroupDescription: "Windows Startup:"

[Files]
Source: "{#StageDir}\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\{#MyUiExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\assets\fluent-clipboard.ico"; DestDir: "{app}"; DestName: "fluent-clipboard.ico"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Parameters: "--open-on-start"; IconFilename: "{app}\fluent-clipboard.ico"; Tasks: startmenuicon
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Parameters: "--open-on-start"; IconFilename: "{app}\fluent-clipboard.ico"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "FluentClipboard"; ValueData: """{app}\{#MyAppExeName}"""; Flags: uninsdeletevalue; Tasks: startup

[Run]
Filename: "{app}\{#MyAppExeName}"; Parameters: "--open-on-start"; Description: "Launch {#MyAppName}"; Flags: nowait runhidden postinstall skipifsilent

[Code]
procedure StopAppProcesses();
var
  ResultCode: Integer;
begin
  Exec('taskkill.exe', '/F /IM {#MyUiExeName}', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec('taskkill.exe', '/F /IM {#MyAppExeName}', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  // Stop any legacy ClipVault instances from earlier builds
  Exec('taskkill.exe', '/F /IM clipvault-ui.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec('taskkill.exe', '/F /IM clipvault.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(250);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopAppProcesses();
  RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'ClipVault');
  Result := '';
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  VaultDir: String;
begin
  if CurUninstallStep = usUninstall then
  begin
    StopAppProcesses();
  end
  else if CurUninstallStep = usPostUninstall then
  begin
    VaultDir := ExpandConstant('{localappdata}\FluentClipboard');
    if (not UninstallSilent()) and DirExists(VaultDir) then
    begin
      if MsgBox('Remove saved clipboard history?', mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
      begin
        DelTree(VaultDir, True, True, True);
      end;
    end;
  end;
end;
