; DeskControl Windows installer (Inno Setup 6).
; Build with deploy\installer\build-installer.ps1 (passes /DMyAppVersion=<Cargo version>).
;
; rdesk.exe is linked with a static C runtime (.cargo/config.toml), so no
; Visual C++ Redistributable is required. The only optional system component
; is Media Foundation (mfplat.dll), which "N" editions of Windows lack.

#define MyAppName "DeskControl"
#ifndef MyAppVersion
  #define MyAppVersion "0.0.0"
#endif
#define MyAppPublisher "TarDEV"
#define MyAppExeName "rdesk.exe"
#define FirewallRule "DeskControl"

[Setup]
AppId={{8D6B4F1A-7C91-4B2E-9F60-3A2C5D8E9A11}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
VersionInfoVersion={#MyAppVersion}
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
AllowNoIcons=yes
OutputDir=..\..\target\package
OutputBaseFilename=DeskControl-Setup-v{#MyAppVersion}-win64
SetupIconFile=..\..\assets\deskcontrol.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
CloseApplications=force
RestartApplications=no
UsedUserAreasWarning=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"
Name: "autostart"; Description: "Start DeskControl when I sign in (runs in the tray)"; GroupDescription: "System integration:"
Name: "installservice"; Description: "Install DeskControl Windows Service (unattended access before login / at UAC prompts)"; GroupDescription: "System integration:"; Flags: unchecked
Name: "firewall"; Description: "Allow DeskControl through Windows Firewall (faster direct LAN / peer-to-peer connections)"; GroupDescription: "System integration:"

[Files]
Source: "..\..\target\release\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\assets\deskcontrol.ico"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{group}\DeskControl logs"; Filename: "{userappdata}\tardev\rdesk\config\logs"
Name: "{group}\{cm:UninstallProgram,{#MyAppName}}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Dirs]
Name: "{userappdata}\tardev\rdesk\config\logs"

[Run]
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""{#FirewallRule}"""; Flags: runhidden waituntilterminated; Tasks: firewall
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall add rule name=""{#FirewallRule}"" dir=in action=allow program=""{app}\{#MyAppExeName}"" enable=yes profile=any"; Flags: runhidden waituntilterminated; Tasks: firewall
Filename: "{app}\{#MyAppExeName}"; Parameters: "--set-autostart on"; Tasks: autostart; Flags: runhidden waituntilterminated runasoriginaluser
Filename: "{app}\{#MyAppExeName}"; Parameters: "--set-autostart off"; Tasks: not autostart; Flags: runhidden waituntilterminated runasoriginaluser
Filename: "{app}\{#MyAppExeName}"; Parameters: "--install-service"; Tasks: installservice; Flags: runhidden waituntilterminated; StatusMsg: "Installing DeskControl service..."
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent runasoriginaluser

[UninstallRun]
Filename: "{app}\{#MyAppExeName}"; Parameters: "--set-autostart off"; Flags: runhidden waituntilterminated; RunOnceId: "DisableAutostart"
Filename: "{app}\{#MyAppExeName}"; Parameters: "--uninstall-service"; Flags: runhidden waituntilterminated; RunOnceId: "UninstallService"
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""{#FirewallRule}"""; Flags: runhidden waituntilterminated; RunOnceId: "DeleteFirewallRule"
Filename: "{sys}\taskkill.exe"; Parameters: "/F /IM {#MyAppExeName}"; Flags: runhidden waituntilterminated; RunOnceId: "KillRdesk"

[Code]
var
  ServiceWasInstalled: Boolean;

function IsServiceInstalled(): Boolean;
var
  ResultCode: Integer;
begin
  Result := Exec(ExpandConstant('{sys}\sc.exe'), 'query rdesk', '', SW_HIDE, ewWaitUntilTerminated, ResultCode)
    and (ResultCode = 0);
end;

procedure StopDeskControl();
var
  ResultCode: Integer;
begin
  { The service (LocalSystem) and its host agent keep rdesk.exe locked; the
    Restart Manager cannot close them, so stop them explicitly. The service
    is re-registered by the "installservice" task or by the user later. }
  Exec(ExpandConstant('{sys}\sc.exe'), 'stop rdesk', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(1500);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM {#MyAppExeName}', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(500);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  ServiceWasInstalled := IsServiceInstalled();
  StopDeskControl();
  Result := '';
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  ResultCode: Integer;
begin
  { Upgrade: bring back a service that existed before, if the user did not
    ask to (re)install it in this run. }
  if (CurStep = ssPostInstall) and ServiceWasInstalled and not WizardIsTaskSelected('installservice') then
    Exec(ExpandConstant('{sys}\sc.exe'), 'start rdesk', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
end;

function InitializeSetup(): Boolean;
begin
  Result := True;
  if not FileExists(ExpandConstant('{sys}\mfplat.dll')) then
  begin
    Result := MsgBox(
      'Media Foundation (mfplat.dll) was not found on this PC.' + #13#10 + #13#10 +
      'This usually means a Windows "N" edition without the Media Feature Pack. ' +
      'DeskControl will not start until it is installed:' + #13#10 +
      'Settings > Apps > Optional features > Add a feature > "Media Feature Pack".' + #13#10 + #13#10 +
      'Continue installing anyway?',
      mbConfirmation, MB_YESNO) = IDYES;
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
    StopDeskControl();
end;
