#define MyAppName "ClipVault"
#ifndef MyAppVersion
  #define MyAppVersion "0.1.0"
#endif
#ifndef StageDir
  #define StageDir "..\target\release"
#endif
#define MyAppPublisher "ClipVault Contributors"
#define MyAppExeName "clipvault.exe"
#define MyUiExeName "clipvault-ui.exe"

[Setup]
AppId={{9A3E5C12-7D84-4B19-9F60-2E4C8A1B7701}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
DefaultDirName={localappdata}\Programs\ClipVault
DisableProgramGroupPage=yes
LicenseFile=..\LICENSE
OutputDir=..\dist
OutputBaseFilename=ClipVault-Setup-{#MyAppVersion}
SetupIconFile=..\assets\clipvault.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName}
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
Compression=lzma2/normal
SolidCompression=no
VersionInfoCompany={#MyAppPublisher}
VersionInfoDescription={#MyAppName} Lightweight Windows 11 Clipboard Manager
VersionInfoTextVersion={#MyAppVersion}.0
VersionInfoVersion={#MyAppVersion}.0
VersionInfoProductName={#MyAppName}
VersionInfoProductVersion={#MyAppVersion}.0
VersionInfoOriginalFileName=ClipVault-Setup-{#MyAppVersion}.exe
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
Name: "startup"; Description: "Start ClipVault background host automatically with Windows"; GroupDescription: "Windows Startup:"

[Files]
Source: "{#StageDir}\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\{#MyUiExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\assets\clipvault.ico"; DestDir: "{app}"; DestName: "clipvault.ico"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\ClipVault"; Filename: "{app}\{#MyAppExeName}"; Parameters: "--open-on-start"; IconFilename: "{app}\clipvault.ico"; Tasks: startmenuicon
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Parameters: "--open-on-start"; IconFilename: "{app}\clipvault.ico"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "ClipVault"; ValueData: """{app}\{#MyAppExeName}"""; Flags: uninsdeletevalue; Tasks: startup

[Run]
Filename: "{app}\{#MyAppExeName}"; Parameters: "--open-on-start"; Description: "Launch ClipVault"; Flags: nowait runhidden postinstall skipifsilent

[Code]
procedure StopClipVaultProcesses();
var
  ResultCode: Integer;
begin
  Exec('taskkill.exe', '/F /IM {#MyUiExeName}', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec('taskkill.exe', '/F /IM {#MyAppExeName}', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(250);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopClipVaultProcesses();
  Result := '';
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  VaultDir: String;
begin
  if CurUninstallStep = usUninstall then
  begin
    StopClipVaultProcesses();
  end
  else if CurUninstallStep = usPostUninstall then
  begin
    VaultDir := ExpandConstant('{localappdata}\ClipVault');
    if (not UninstallSilent()) and DirExists(VaultDir) then
    begin
      if MsgBox('Remove your local ClipVault clipboard database, thumbnails, and snapshots in:' + #13#10 + VaultDir + '?', mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
      begin
        DelTree(VaultDir, True, True, True);
      end;
    end;
  end;
end;
