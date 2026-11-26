; Swarmplay Windows x64 Per-User Installer (Inno Setup 6)
; Requires Inno Setup 6.1+ for CreateDownloadPage with SHA-256 verification.

#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif
#ifndef StageDir
  #define StageDir "..\..\build\windows-stage"
#endif
#ifndef OutputDirPath
  #define OutputDirPath "..\..\dist"
#endif
#ifndef DefaultMpvUrl
  #define DefaultMpvUrl "https://downloads.sourceforge.net/project/mpv-player-windows/64bit/mpv-x86_64-20261108-git-55d3feb45c.7z"
#endif
#ifndef DefaultMpvSha256
  #define DefaultMpvSha256 "465faafbf90527421ccc304870f02e59f3f47d3361a6f526ef95f40f8f2c2459"
#endif

[Setup]
AppId={{8F6C6C3A-9D5B-4B7A-9F2E-7C1D4B8E9A12}}
AppName=Swarmplay
AppVersion={#AppVersion}
AppPublisher=Swarmplay Contributors
AppPublisherURL=https://github.com/PavluntiyJ/swarmplay
AppSupportURL=https://github.com/PavluntiyJ/swarmplay/issues
AppUpdatesURL=https://github.com/PavluntiyJ/swarmplay/releases
DefaultDirName={autopf}\Swarmplay
DefaultGroupName=Swarmplay
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutputDirPath}
OutputBaseFilename=swarmplay-{#AppVersion}-windows-x64-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ChangesAssociations=yes
CloseApplications=yes
UninstallDisplayIcon={app}\swarmplay.exe

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "registerprotocol"; Description: "Open Ace Stream links (acestream://) with Swarmplay"; GroupDescription: "Protocol integration:"; Flags: checkedonce
Name: "desktopicon"; Description: "Create a &desktop shortcut"; GroupDescription: "Additional shortcuts:"; Flags: unchecked

[Files]
Source: "{#StageDir}\swarmplay.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\outpace.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\THIRD_PARTY_NOTICES.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\licenses\*"; DestDir: "{app}\licenses"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "{#StageDir}\mpv-config\*"; DestDir: "{app}\mpv-config"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\Swarmplay"; Filename: "{app}\swarmplay.exe"
Name: "{autodesktop}\Swarmplay"; Filename: "{app}\swarmplay.exe"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Classes\acestream"; ValueType: string; ValueName: ""; ValueData: "URL:Ace Stream Protocol"; Tasks: registerprotocol; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\acestream"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""; Tasks: registerprotocol
Root: HKCU; Subkey: "Software\Classes\acestream"; ValueType: dword; ValueName: "SwarmplayManaged"; ValueData: "1"; Tasks: registerprotocol
Root: HKCU; Subkey: "Software\Classes\acestream\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: """{app}\swarmplay.exe"",0"; Tasks: registerprotocol
Root: HKCU; Subkey: "Software\Classes\acestream\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\swarmplay.exe"" ""%1"""; Tasks: registerprotocol

[UninstallDelete]
Type: filesandordirs; Name: "{app}\mpv"

[Code]
var
  DownloadPage: TDownloadWizardPage;
  MpvUrl: string;
  MpvSha256: string;

function OnDownloadProgress(const Url, FileName: string; const Progress, ProgressMax: Int64): Boolean;
begin
  if ProgressMax <> 0 then
    Log(Format('Downloading mpv: %d of %d bytes', [Progress, ProgressMax]))
  else
    Log(Format('Downloading mpv: %d bytes', [Progress]));
  Result := True;
end;

procedure InitializeWizard;
begin
  MpvUrl := ExpandConstant('{param:MPVURL|{#DefaultMpvUrl}}');
  MpvSha256 := Lowercase(ExpandConstant('{param:MPVSHA256|{#DefaultMpvSha256}}'));
  DownloadPage := CreateDownloadPage(
    SetupMessage(msgWizardPreparing),
    'Downloading verified mpv media player...',
    @OnDownloadProgress
  );
end;

function NextButtonClick(CurPageID: Integer): Boolean;
var
  RetryChoice: Integer;
begin
  Result := True;
  if CurPageID = wpReady then
  begin
    while True do
    begin
      DownloadPage.Clear;
      DownloadPage.Add(MpvUrl, 'mpv.7z', MpvSha256);
      DownloadPage.Show;
      try
        DownloadPage.Download;
        Result := True;
        Break;
      except
        if DownloadPage.AbortedByUser then
        begin
          Result := False;
          Break;
        end;
        RetryChoice := SuppressibleMsgBox(
          'Failed to download or verify mpv (SHA-256 check required).' + #13#10#13#10 +
          GetExceptionMessage + #13#10#13#10 +
          'Check your internet connection and click Retry, or Cancel to abort installation.',
          mbError, MB_RETRYCANCEL, IDCANCEL
        );
        if RetryChoice <> IDRETRY then
        begin
          Result := False;
          Break;
        end;
      finally
        DownloadPage.Hide;
      end;
    end;
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  ArchivePath: string;
  ExtractArgs: string;
  ResultCode: Integer;
begin
  if CurStep = ssPostInstall then
  begin
    ArchivePath := ExpandConstant('{tmp}\mpv.7z');
    if not FileExists(ArchivePath) then
      RaiseException('Downloaded mpv archive is missing from temporary directory.');

    ExtractArgs := Format(
      '--extract-mpv-archive "%s" --expected-sha256 "%s" --dest "%s"',
      [ArchivePath, MpvSha256, ExpandConstant('{app}\mpv')]
    );
    if not Exec(ExpandConstant('{app}\swarmplay.exe'), ExtractArgs, '', SW_HIDE, ewWaitUntilTerminated, ResultCode) or (ResultCode <> 0) then
      RaiseException(Format('Failed to verify and extract mpv archive (exit code %d).', [ResultCode]));

    DeleteFile(ArchivePath);
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  ManagedFlag: Cardinal;
begin
  if CurUninstallStep = usUninstall then
  begin
    if RegQueryDWordValue(HKCU, 'Software\Classes\acestream', 'SwarmplayManaged', ManagedFlag) then
    begin
      if ManagedFlag = 1 then
        RegDeleteKeyIncludingSubkeys(HKCU, 'Software\Classes\acestream');
    end;
  end;
end;
