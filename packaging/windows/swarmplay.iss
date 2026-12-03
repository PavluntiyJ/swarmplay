; Swarmplay Windows x64 per-user installer (Inno Setup 7.1.x).
;
; Built by scripts/build-windows-installer.ps1, which passes the version, staging directory,
; and the pinned mpv URL / SHA-256 values from third-party.toml. Directives and Pascal Script
; follow the Inno Setup 7.1.1 help (SetupArchitecture, LanguageDetectionMethod,
; TDownloadWizardPage, GetSHA256OfFile, UninstallSilent, AppMutex).
;
; Behavior matches the portable build:
;   - per-user install, no UAC (PrivilegesRequired=lowest);
;   - mpv is downloaded with progress, verified by SHA-256, and offered for Retry on failure;
;     an existing {app}\mpv\mpv.exe whose SHA-256 matches the pin is kept (no re-download);
;   - optional stream-link registration through `swarmplay.exe --register` (same code path
;     as the portable first run), offered on a fresh install only; afterwards the player menu
;     ("Swarmplay > Link handling") owns it and upgrades leave it unchanged;
;   - upgrade in place keeps settings (%APPDATA%), link handling, and the verified mpv folder;
;   - the Start menu shortcut starts swarmplay.exe without a link: it opens the player window
;     that waits for a pasted link, or focuses the already open window;
;   - uninstall runs `swarmplay.exe --unregister` (removes the link handler only if it still
;     launches Swarmplay), removes program files and mpv, and asks before deleting user data.

#if Ver < EncodeVer(7, 1, 0)
  #error Inno Setup 7.1.0 or newer is required (scripts/build-windows-installer.ps1 installs 7.1.1 via winget).
#endif

#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif
#ifndef StageDir
  #define StageDir "..\..\build\windows-stage"
#endif
#ifndef OutputDirPath
  #define OutputDirPath "..\..\dist"
#endif
#ifndef MpvUrl
  #error MpvUrl must be passed by scripts/build-windows-installer.ps1 (from third-party.toml)
#endif
#ifndef MpvSha256
  #error MpvSha256 must be passed by scripts/build-windows-installer.ps1 (from third-party.toml)
#endif
#ifndef MpvExeSha256
  #error MpvExeSha256 must be passed by scripts/build-windows-installer.ps1 (from third-party.toml)
#endif

#define AppIdGuid "8F6C6C3A-9D5B-4B7A-9F2E-7C1D4B8E9A12"

[Setup]
AppId={{{#AppIdGuid}}
AppName=Swarmplay
AppVersion={#AppVersion}
AppPublisher=Swarmplay Contributors
AppPublisherURL=https://github.com/PavluntiyJ/swarmplay
AppSupportURL=https://github.com/PavluntiyJ/swarmplay/issues
AppUpdatesURL=https://github.com/PavluntiyJ/swarmplay/releases
; Must match app_mutex::NAME in src/main.rs: Setup/Uninstall ask the user to close a running
; player or engine instead of failing on locked files.
AppMutex=SwarmplayRunningMutex
SetupArchitecture=x64
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=lowest
; {autopf} resolves to the per-user Programs folder (%LOCALAPPDATA%\Programs) in this mode.
DefaultDirName={autopf}\Swarmplay
DefaultGroupName=Swarmplay
DisableProgramGroupPage=yes
UsePreviousAppDir=yes
UsePreviousTasks=yes
LanguageDetectionMethod=uilanguage
ShowLanguageDialog=no
OutputDir={#OutputDirPath}
OutputBaseFilename=swarmplay-{#AppVersion}-windows-x64-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ChangesAssociations=yes
CloseApplications=yes
UninstallDisplayName=Swarmplay
UninstallDisplayIcon={app}\swarmplay.exe
; Icon of setup.exe and of the uninstaller it writes (unins000.exe). Generated, together with
; the icon embedded in swarmplay.exe, by scripts/generate-icons.py.
SetupIconFile=..\..\assets\icon\swarmplay.ico

[Languages]
; The first entry is the fallback when the Windows UI language has no match.
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "russian"; MessagesFile: "compiler:Languages\Russian.isl"

[CustomMessages]
english.LinkGroup=Link handling:
english.RegisterLinks=Open acestream:// links and .acelive files in Swarmplay
english.DownloadingMpv=Downloading and verifying the mpv media player...
english.MpvDownloadFailed=Failed to download or verify mpv (SHA-256 check).%n%n%1%n%nCheck your internet connection and click Retry, or Cancel to stop the installation.
english.MpvExtractFailed=Failed to verify and unpack mpv (exit code %1).
english.MpvArchiveMissing=The downloaded mpv archive is missing.
english.RemoveUserData=Also delete your Swarmplay settings, logs, and engine cache?%n%nChoose No to keep them for a later reinstall.
russian.LinkGroup=Обработка ссылок:
russian.RegisterLinks=Открывать ссылки acestream:// и файлы .acelive в Swarmplay
russian.DownloadingMpv=Загрузка и проверка медиаплеера mpv...
russian.MpvDownloadFailed=Не удалось загрузить или проверить mpv (проверка SHA-256).%n%n%1%n%nПроверьте подключение к интернету и нажмите «Повторить» или «Отмена», чтобы прервать установку.
russian.MpvExtractFailed=Не удалось проверить и распаковать mpv (код завершения %1).
russian.MpvArchiveMissing=Загруженный архив mpv не найден.
russian.RemoveUserData=Удалить также настройки, журналы и кэш движка Swarmplay?%n%nВыберите «Нет», чтобы сохранить их для повторной установки.

[Tasks]
; Offered on a fresh install only. Afterwards the player menu ("Swarmplay > Link handling")
; owns this setting, and an upgrade keeps the current registry state instead of re-applying
; an old checkbox choice, so the two never contradict each other.
Name: "registerlinks"; Description: "{cm:RegisterLinks}"; GroupDescription: "{cm:LinkGroup}"; Check: IsFreshInstall
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#StageDir}\swarmplay.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\outpace.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\THIRD_PARTY_NOTICES.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\licenses\*"; DestDir: "{app}\licenses"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "{#StageDir}\mpv-config\*"; DestDir: "{app}\mpv-config"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
; No Parameters: swarmplay.exe without a link opens (or focuses) the player window.
; The icon is the one embedded in swarmplay.exe (first icon group, index 0).
Name: "{autoprograms}\Swarmplay"; Filename: "{app}\swarmplay.exe"; WorkingDir: "{app}"; IconFilename: "{app}\swarmplay.exe"; IconIndex: 0; Comment: "Swarmplay player"
Name: "{autodesktop}\Swarmplay"; Filename: "{app}\swarmplay.exe"; WorkingDir: "{app}"; IconFilename: "{app}\swarmplay.exe"; IconIndex: 0; Comment: "Swarmplay player"; Tasks: desktopicon

[Run]
; Same registration code as the portable build (HKCU\Software\Classes, ownership marker).
; Runs on a fresh install only (the task is hidden on upgrade). Unregistering happens on
; uninstall in [Code], and only when the handler points at THIS install, so a portable copy's
; registration is never touched.
Filename: "{app}\swarmplay.exe"; Parameters: "--register"; Flags: runhidden waituntilterminated; Tasks: registerlinks
; "Launch Swarmplay" checkbox on the Finish page (checked by default), so a first-time user
; sees the empty player window instead of having to find the Start menu entry. Skipped for
; silent installs (CI smoke test, scripted deployments).
Filename: "{app}\swarmplay.exe"; WorkingDir: "{app}"; Description: "{cm:LaunchProgram,Swarmplay}"; Flags: postinstall nowait skipifsilent

[InstallDelete]
; Upgrades replace the player scripts completely, so files a newer uosc dropped never linger.
Type: filesandordirs; Name: "{app}\mpv-config"

[UninstallDelete]
Type: filesandordirs; Name: "{app}\mpv"
Type: files; Name: "{app}\mpv.download.part"
Type: filesandordirs; Name: "{app}\mpv.staging"
Type: filesandordirs; Name: "{app}\mpv.old"
Type: files; Name: "{app}\mpv.install.lock"
Type: dirifempty; Name: "{app}"

[Code]
var
  DownloadPage: TDownloadWizardPage;
  MpvUrl: String;
  MpvSha256: String;
  MpvExeSha256: String;
  NeedMpvExtract: Boolean;
  FreshInstall: Boolean;

{ No earlier per-user install of this AppId: the link checkbox is offered only then. }
function IsFreshInstall: Boolean;
begin
  Result := FreshInstall;
end;

function InitializeSetup: Boolean;
begin
  // Per-user installs record their uninstall entry under HKCU as "{<AppId>}_is1".
  FreshInstall := not RegKeyExists(HKCU,
    'Software\Microsoft\Windows\CurrentVersion\Uninstall\{' + '{#AppIdGuid}' + '}_is1');
  Log(Format('Fresh install: %d', [Ord(FreshInstall)]));
  Result := True;
end;

{ True when the per-user link handler launches this install's swarmplay.exe. }
function LinkHandlerPointsToThisInstall: Boolean;
var
  Command: String;
begin
  Result := RegQueryStringValue(HKCU, 'Software\Classes\acestream\shell\open\command', '', Command)
    and (Pos(Lowercase(ExpandConstant('"{app}\swarmplay.exe"')), Lowercase(Command)) = 1);
end;

{ Runs `swarmplay.exe --unregister` (which re-checks ownership) for this install only. }
procedure UnregisterLinksOfThisInstall;
var
  ResultCode: Integer;
begin
  if not LinkHandlerPointsToThisInstall then
  begin
    Log('Link handler does not point to this install; leaving it untouched.');
    Exit;
  end;
  if not Exec(ExpandConstant('{app}\swarmplay.exe'), '--unregister', '', SW_HIDE, ewWaitUntilTerminated, ResultCode)
      or (ResultCode <> 0) then
    Log(Format('swarmplay.exe --unregister failed (exit code %d)', [ResultCode]));
end;


function OnDownloadProgress(const Url, FileName: String; const Progress, ProgressMax: Int64): Boolean;
begin
  if ProgressMax <> 0 then
    Log(Format('Downloading mpv: %d of %d bytes', [Progress, ProgressMax]))
  else
    Log(Format('Downloading mpv: %d bytes', [Progress]));
  Result := True;
end;

procedure InitializeWizard;
begin
#ifdef AllowMpvOverride
  // Test builds only (ISCC /DAllowMpvOverride): /MPVURL= and /MPVSHA256= point at a mirror.
  // A release installer always uses the pins from third-party.toml.
  MpvUrl := ExpandConstant('{param:MPVURL|{#MpvUrl}}');
  MpvSha256 := Lowercase(ExpandConstant('{param:MPVSHA256|{#MpvSha256}}'));
#else
  MpvUrl := '{#MpvUrl}';
  MpvSha256 := Lowercase('{#MpvSha256}');
#endif
  MpvExeSha256 := Lowercase('{#MpvExeSha256}');
  NeedMpvExtract := False;
  DownloadPage := CreateDownloadPage(SetupMessage(msgWizardPreparing), CustomMessage('DownloadingMpv'), @OnDownloadProgress);
  DownloadPage.ShowBaseNameInsteadOfUrl := True;
end;

{ True when an earlier install already left the pinned, verified mpv.exe in place. }
function PinnedMpvAlreadyInstalled: Boolean;
var
  ExePath: String;
begin
  Result := False;
  ExePath := ExpandConstant('{app}\mpv\mpv.exe');
  if not FileExists(ExePath) then
    Exit;
  try
    Result := Lowercase(GetSHA256OfFile(ExePath)) = MpvExeSha256;
  except
    Result := False;
  end;
  if Result then
    Log('Keeping existing mpv: SHA-256 matches the pinned build.')
  else
    Log('Existing mpv does not match the pinned SHA-256; downloading again.');
end;

function DownloadMpvWithRetry: Boolean;
begin
  Result := False;
  while True do
  begin
    DownloadPage.Clear;
    DownloadPage.Add(MpvUrl, 'mpv.7z', MpvSha256);
    DownloadPage.Show;
    try
      try
        DownloadPage.Download;
        Result := True;
        Exit;
      except
        if DownloadPage.AbortedByUser then
        begin
          Log('mpv download aborted by user.');
          Exit;
        end;
        if SuppressibleMsgBox(FmtMessage(CustomMessage('MpvDownloadFailed'), [GetExceptionMessage]),
            mbError, MB_RETRYCANCEL, IDCANCEL) <> IDRETRY then
          Exit;
      end;
    finally
      DownloadPage.Hide;
    end;
  end;
end;

function NextButtonClick(CurPageID: Integer): Boolean;
begin
  Result := True;
  if CurPageID = wpReady then
  begin
    if PinnedMpvAlreadyInstalled then
      NeedMpvExtract := False
    else
    begin
      Result := DownloadMpvWithRetry;
      NeedMpvExtract := Result;
    end;
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  ArchivePath: String;
  Params: String;
  ResultCode: Integer;
begin
  if (CurStep = ssPostInstall) and NeedMpvExtract then
  begin
    ArchivePath := ExpandConstant('{tmp}\mpv.7z');
    if not FileExists(ArchivePath) then
      RaiseException(CustomMessage('MpvArchiveMissing'));
    // swarmplay.exe re-verifies the SHA-256, unpacks into mpv.staging, and swaps it in atomically.
    // Keep the argument array on this line: a [Code] line starting with "[" is read as a section tag.
    Params := Format('--extract-mpv-archive "%s" --expected-sha256 "%s" --dest "%s"', [ArchivePath, MpvSha256, ExpandConstant('{app}\mpv')]);
    if not Exec(ExpandConstant('{app}\swarmplay.exe'), Params, '', SW_HIDE, ewWaitUntilTerminated, ResultCode)
        or (ResultCode <> 0) then
      RaiseException(FmtMessage(CustomMessage('MpvExtractFailed'), [IntToStr(ResultCode)]));
    DeleteFile(ArchivePath);
  end;
end;

{ Per-user data written by Swarmplay (directories crate: org "swarmplay", app "Swarmplay"). }
procedure DeleteUserData;
var
  LocalRoot, RoamingRoot: String;
begin
  LocalRoot := ExpandConstant('{localappdata}\swarmplay');
  RoamingRoot := ExpandConstant('{userappdata}\swarmplay');
  DelTree(LocalRoot + '\Swarmplay', True, True, True);
  DelTree(RoamingRoot + '\Swarmplay', True, True, True);
  RemoveDir(LocalRoot);
  RemoveDir(RoamingRoot);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  // usUninstall runs before any file is removed, so swarmplay.exe is still available.
  if CurUninstallStep = usUninstall then
    UnregisterLinksOfThisInstall;
  // Silent uninstall never deletes user data; interactive uninstall asks (default: keep).
  if (CurUninstallStep = usPostUninstall) and not UninstallSilent then
  begin
    if MsgBox(CustomMessage('RemoveUserData'), mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
      DeleteUserData;
  end;
end;
