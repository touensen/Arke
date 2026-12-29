; Arke's installer (Inno Setup 6.7.4 or later; 6.6 brought dark mode).
;
;   iscc /DAppVersion=0.4.0 /DArch=x64 /DSourceExe=..\dist\arke-0.4.0.exe /O..\dist installer\arke.iss
;
; `cargo xtask build` runs this when Inno Setup is installed. It installs for the current user by
; default (%LOCALAPPDATA%\Programs\Arke, no administrator approval); the first dialog also offers
; "all users" (Program Files). Besides the files it only writes the uninstall entry Windows lists
; under Settings > Apps, and for all users Arke's COM class (see [Registry]).
;
; Arke's own updater runs a newer setup with /VERYSILENT /SUPPRESSMSGBOXES /NORESTART
; /NOREDIRECTIONGUARD, and /LAUNCH to start Arke again when it is done (with /BACKGROUND: in the
; background, no window). Without /LAUNCH (Arke was quit) nothing starts; the next start is the new
; version.
;
; RedirectionGuard (#406): Inno Setup 6.7.0 and later turn on this Windows mitigation for Setup,
; and a process with it can't follow junctions a standard user made (Scoop's `current`: os error
; 448). 6.7.0 to 6.7.3 pass it on to the Arke started by [Run], and so does 6.7.4 when Setup didn't
; have to ask for elevation, as in a per-user install; Arke then starts itself again through the
; desktop shell (crates/app/src/platform/windows/redirection_guard.rs). An update is per-user and
; silent, so the updater turns the mitigation off for it (/NOREDIRECTIONGUARD); an install started
; by hand keeps it.
; Uninstalling runs `arke.exe --uninstall --quiet` first, which undoes what Arke changed itself
; (the search service, "Open folders in Arke", saved passwords, its data folders). Settings are
; kept or removed as asked; /KEEPSETTINGS or /REMOVESETTINGS answer for the in-app "Remove Arke".
;
; The program file goes in as arke.exe.new, is started once to see that it runs, and takes the name
; arke.exe by two renames, the old one becoming arke.exe.kept (`PutNewIn`). Left to Inno Setup, the
; old file is deleted before the new one takes its name, and rolling back doesn't bring it back, so
; a rename that failed left no Arke at all (#1723); and whatever runs from arke.exe had to be ended
; first, with the windows of the programs in Arke's menu helper (#1739). A running program can be
; renamed, and goes on with the file it started from.
; When an update fails, the old version is there or goes back, and is started again. If no arke.exe
; can be had at all (something refuses the name, #3043), folders are handed back to File Explorer and
; the old version runs as arke.exe.kept until it can take its name back. Setup's log is kept as
; setup-failed.log beside Arke's own log, and the download's signature is renamed to .failed: no
; Arke runs a download without its signature, and one that knows the mark doesn't put that version
; in by itself again (crates/app/src/update.rs, `failed_setups`).

; 6.7.0 to 6.7.3 pass RedirectionGuard on to the programs [Run] starts (see above).
#if Ver < EncodeVer(6,7,4)
  #error Inno Setup 6.7.4 or later is needed (6.7.0 to 6.7.3 pass RedirectionGuard on to Arke, #406)
#endif

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef Arch
  #define Arch "x64"
#endif
; Previews only: /DWizardMode=light or dark; releases follow Windows (dynamic).
#ifndef WizardMode
  #define WizardMode "dynamic"
#endif
#ifndef SourceExe
  #error Pass /DSourceExe=<path to arke.exe>
#endif
#if Arch == "arm64"
  #define ArchSuffix "-arm64"
  #define ArchAllowed "arm64"
#else
  #define ArchSuffix ""
  #define ArchAllowed "x64compatible"
#endif

[Setup]
AppId={{3593FF9D-559F-4CAF-98F5-21A310C846D4}
AppName=Arke
AppVersion={#AppVersion}
AppVerName=Arke {#AppVersion}
AppPublisher=Arke contributors
AppPublisherURL=https://github.com/Koimsurai/Arke
AppSupportURL=https://github.com/Koimsurai/Arke/issues
AppUpdatesURL=https://github.com/Koimsurai/Arke/releases
VersionInfoVersion={#Copy(AppVersion, 1, Pos("-", AppVersion + "-") - 1)}
VersionInfoProductName=Arke
VersionInfoDescription=Arke setup
DefaultDirName={autopf}\Arke
DisableProgramGroupPage=yes
DisableReadyPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed={#ArchAllowed}
ArchitecturesInstallIn64BitMode={#ArchAllowed}
MinVersion=10.0.17763
OutputBaseFilename=arke-{#AppVersion}{#ArchSuffix}-setup
SetupIconFile=..\crates\app\assets\brand\arke.ico
UninstallDisplayIcon={app}\arke.exe
UninstallDisplayName=Arke
WizardStyle=modern {#WizardMode}
WizardSizePercent=100
WizardImageFile=wizard-100.bmp,wizard-125.bmp,wizard-150.bmp,wizard-175.bmp,wizard-200.bmp
WizardSmallImageFile=wizard-small-100.bmp,wizard-small-125.bmp,wizard-small-150.bmp,wizard-small-175.bmp,wizard-small-200.bmp
; Dynamic mode takes separate images for dark; the transparent ones work on both backgrounds.
WizardImageFileDynamicDark=wizard-100.bmp,wizard-125.bmp,wizard-150.bmp,wizard-175.bmp,wizard-200.bmp
WizardSmallImageFileDynamicDark=wizard-small-100.bmp,wizard-small-125.bmp,wizard-small-150.bmp,wizard-small-175.bmp,wizard-small-200.bmp
WizardImageAlphaFormat=defined
WizardImageStretch=no
WizardImageBackColor=$fbfbfb
WizardImageBackColorDynamicDark=$272727
Compression=lzma2/max
SolidCompression=yes
; Arke is asked to quit first (PrepareToInstall). Nothing else is closed: see above.
CloseApplications=no
RestartApplications=no
; A log in the temp folder every time: an update runs unseen, and its log says why it failed.
SetupLogging=yes

; Every language of the app that this Inno Setup has a translation for. Some ship as unofficial
; translations, and which ones differ between versions, so each is added only when its file is
; there. The names are the language codes of the app, lower case without the dash (`ptbr`).
#define ZhTw FileExists(CompilerPath + "Languages\ChineseTraditional.isl")
#define ZhCn FileExists(CompilerPath + "Languages\ChineseSimplified.isl")
#define LangJa FileExists(CompilerPath + "Languages\Japanese.isl")
#define LangDe FileExists(CompilerPath + "Languages\German.isl")
#define LangEs FileExists(CompilerPath + "Languages\Spanish.isl")
#define LangPtBr FileExists(CompilerPath + "Languages\BrazilianPortuguese.isl")
#define LangRu FileExists(CompilerPath + "Languages\Russian.isl")
#define LangFr FileExists(CompilerPath + "Languages\French.isl")
#define LangKo FileExists(CompilerPath + "Languages\Korean.isl")
#define LangTh FileExists(CompilerPath + "Languages\Thai.isl")
#define LangVi FileExists(CompilerPath + "Languages\Vietnamese.isl")
#define LangIt FileExists(CompilerPath + "Languages\Italian.isl")
#define LangPl FileExists(CompilerPath + "Languages\Polish.isl")
#define LangUk FileExists(CompilerPath + "Languages\Ukrainian.isl")
#define LangSk FileExists(CompilerPath + "Languages\Slovak.isl")
#define LangCs FileExists(CompilerPath + "Languages\Czech.isl")

; A release build sets ARKE_REQUIRE_ALL_LANGUAGES (the install-inno-setup action does), and then a
; language whose file is missing stops the build instead of being left out of the installer (#2301).
; A local build without it still skips what its Inno Setup lacks.
#define Strict (GetEnv("ARKE_REQUIRE_ALL_LANGUAGES") != "")
#if Strict
#if !ZhTw
#error Languages\ChineseTraditional.isl is missing from Inno Setup
#endif
#if !ZhCn
#error Languages\ChineseSimplified.isl is missing from Inno Setup
#endif
#if !LangJa
#error Languages\Japanese.isl is missing from Inno Setup
#endif
#if !LangDe
#error Languages\German.isl is missing from Inno Setup
#endif
#if !LangEs
#error Languages\Spanish.isl is missing from Inno Setup
#endif
#if !LangPtBr
#error Languages\BrazilianPortuguese.isl is missing from Inno Setup
#endif
#if !LangRu
#error Languages\Russian.isl is missing from Inno Setup
#endif
#if !LangFr
#error Languages\French.isl is missing from Inno Setup
#endif
#if !LangKo
#error Languages\Korean.isl is missing from Inno Setup
#endif
#if !LangTh
#error Languages\Thai.isl is missing from Inno Setup
#endif
#if !LangVi
#error Languages\Vietnamese.isl is missing from Inno Setup
#endif
#if !LangIt
#error Languages\Italian.isl is missing from Inno Setup
#endif
#if !LangPl
#error Languages\Polish.isl is missing from Inno Setup
#endif
#if !LangUk
#error Languages\Ukrainian.isl is missing from Inno Setup
#endif
#if !LangSk
#error Languages\Slovak.isl is missing from Inno Setup
#endif
#if !LangCs
#error Languages\Czech.isl is missing from Inno Setup
#endif
#endif

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
#if ZhTw
Name: "zhtw"; MessagesFile: "compiler:Languages\ChineseTraditional.isl"
#endif
#if ZhCn
Name: "zhcn"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"
#endif
#if LangJa
Name: "ja"; MessagesFile: "compiler:Languages\Japanese.isl"
#endif
#if LangDe
Name: "de"; MessagesFile: "compiler:Languages\German.isl"
#endif
#if LangEs
Name: "es"; MessagesFile: "compiler:Languages\Spanish.isl"
#endif
#if LangPtBr
Name: "ptbr"; MessagesFile: "compiler:Languages\BrazilianPortuguese.isl"
#endif
#if LangRu
Name: "ru"; MessagesFile: "compiler:Languages\Russian.isl"
#endif
#if LangFr
Name: "fr"; MessagesFile: "compiler:Languages\French.isl"
#endif
#if LangKo
Name: "ko"; MessagesFile: "compiler:Languages\Korean.isl"
#endif
#if LangTh
Name: "th"; MessagesFile: "compiler:Languages\Thai.isl"
#endif
#if LangVi
Name: "vi"; MessagesFile: "compiler:Languages\Vietnamese.isl"
#endif
#if LangIt
Name: "it"; MessagesFile: "compiler:Languages\Italian.isl"
#endif
#if LangPl
Name: "pl"; MessagesFile: "compiler:Languages\Polish.isl"
#endif
#if LangUk
Name: "uk"; MessagesFile: "compiler:Languages\Ukrainian.isl"
#endif
#if LangSk
Name: "sk"; MessagesFile: "compiler:Languages\Slovak.isl"
#endif
#if LangCs
Name: "cs"; MessagesFile: "compiler:Languages\Czech.isl"
#endif

[Messages]
; The tasks page starts the install (no Ready page), and its button says so.
en.SelectTasksLabel2=Select the additional tasks you would like Setup to perform while installing [name], then click Install.
#if Arch == "arm64"
; What Setup says on a PC `ArchitecturesAllowed` leaves out (a Windows too old has a message of its
; own). Its usual text blames the version of Windows (#1507).
en.WindowsVersionNotSupported=This is the ARM64 version of Arke, for Windows PCs with an ARM processor. This PC needs the other one: arke-setup.exe, on the same download page.
#if ZhTw
zhtw.WindowsVersionNotSupported=這是 Arke 的 ARM64 版，給使用 ARM 處理器的 Windows 電腦。這台電腦要用另一個安裝檔：同一個下載頁的 arke-setup.exe。
#endif
#if ZhCn
zhcn.WindowsVersionNotSupported=这是 Arke 的 ARM64 版，给使用 ARM 处理器的 Windows 电脑。这台电脑要用另一个安装包：同一个下载页的 arke-setup.exe。
#endif
#if LangJa
ja.WindowsVersionNotSupported=これは ARM64 版の Arke です。ARM プロセッサを搭載した Windows PC 用です。この PC には別のインストーラー arke-setup.exe が必要です。同じダウンロードページにあります。
#endif
#if LangDe
de.WindowsVersionNotSupported=Dies ist die ARM64-Version von Arke für Windows-PCs mit ARM-Prozessor. Dieser PC benötigt die andere Version: arke-setup.exe auf derselben Download-Seite.
#endif
#if LangEs
es.WindowsVersionNotSupported=Esta es la versión ARM64 de Arke, para PC con Windows y procesador ARM. Este PC necesita la otra: arke-setup.exe, en la misma página de descarga.
#endif
#if LangPtBr
ptbr.WindowsVersionNotSupported=Esta é a versão ARM64 do Arke, para PCs com Windows e processador ARM. Este PC precisa da outra: arke-setup.exe, na mesma página de download.
#endif
#if LangRu
ru.WindowsVersionNotSupported=Это версия Arke для ARM64, предназначенная для компьютеров Windows с процессором ARM. Для этого компьютера нужна другая версия: arke-setup.exe на той же странице загрузки.
#endif
#if LangFr
fr.WindowsVersionNotSupported=Ceci est la version ARM64 d'Arke, pour les PC Windows à processeur ARM. Ce PC a besoin de l'autre version : arke-setup.exe, sur la même page de téléchargement.
#endif
#if LangKo
ko.WindowsVersionNotSupported=이 설치 파일은 ARM 프로세서를 사용하는 Windows PC용 Arke ARM64 버전입니다. 이 PC에는 같은 다운로드 페이지에 있는 다른 설치 파일인 arke-setup.exe가 필요합니다.
#endif
#if LangTh
th.WindowsVersionNotSupported=นี่คือ Arke รุ่น ARM64 สำหรับพีซี Windows ที่ใช้โปรเซสเซอร์ ARM พีซีเครื่องนี้ต้องใช้อีกรุ่นหนึ่ง คือ arke-setup.exe ในหน้าดาวน์โหลดเดียวกัน
#endif
#if LangVi
vi.WindowsVersionNotSupported=Đây là bản ARM64 của Arke, dành cho PC Windows dùng bộ xử lý ARM. PC này cần bản còn lại: arke-setup.exe, trên cùng trang tải xuống.
#endif
#if LangIt
it.WindowsVersionNotSupported=Questa è la versione ARM64 di Arke, per PC Windows con processore ARM. Questo PC richiede l'altra versione: arke-setup.exe, nella stessa pagina di download.
#endif
#if LangPl
pl.WindowsVersionNotSupported=To jest wersja ARM64 programu Arke, przeznaczona dla komputerów z systemem Windows i procesorem ARM. Ten komputer wymaga drugiej wersji: arke-setup.exe, na tej samej stronie pobierania.
#endif
#if LangUk
uk.WindowsVersionNotSupported=Це версія Arke для ARM64, призначена для комп'ютерів Windows із процесором ARM. Цьому комп'ютеру потрібна інша версія: arke-setup.exe на тій самій сторінці завантаження.
#endif
#if LangSk
sk.WindowsVersionNotSupported=Toto je verzia Arke pre ARM64, určená pre počítače s Windows a procesorom ARM. Tento počítač potrebuje druhú verziu: arke-setup.exe na tej istej stránke na stiahnutie.
#endif
#if LangCs
cs.WindowsVersionNotSupported=Toto je verze Arke pro ARM64, určená pro počítače s Windows a procesorem ARM. Tento počítač potřebuje druhou verzi: arke-setup.exe na stejné stránce ke stažení.
#endif
#endif

[CustomMessages]
en.KeepSettings=Keep your Arke settings, pinned folders and workspaces for next time?
#if ZhTw
zhtw.KeepSettings=要保留 Arke 的設定、釘選的資料夾和工作區，下次安裝時繼續使用嗎？
#endif
#if ZhCn
zhcn.KeepSettings=要保留 Arke 的设置、固定的文件夹和工作区，下次安装时继续使用吗？
#endif
#if LangJa
ja.KeepSettings=次回のために、Arke の設定、ピン留めしたフォルダー、ワークスペースを保持しますか？
#endif
#if LangDe
de.KeepSettings=Sollen Ihre Arke-Einstellungen, angehefteten Ordner und Arbeitsbereiche für das nächste Mal behalten werden?
#endif
#if LangEs
es.KeepSettings=¿Quieres conservar la configuración de Arke, las carpetas ancladas y los espacios de trabajo para la próxima vez?
#endif
#if LangPtBr
ptbr.KeepSettings=Manter as configurações do Arke, as pastas fixadas e os espaços de trabalho para a próxima vez?
#endif
#if LangRu
ru.KeepSettings=Сохранить параметры Arke, закреплённые папки и рабочие области для следующего раза?
#endif
#if LangFr
fr.KeepSettings=Conserver les paramètres d'Arke, les dossiers épinglés et les espaces de travail pour la prochaine fois ?
#endif
#if LangKo
ko.KeepSettings=다음에 사용할 수 있도록 Arke 설정, 고정한 폴더, 작업 영역을 보관하시겠습니까?
#endif
#if LangTh
th.KeepSettings=เก็บการตั้งค่า Arke โฟลเดอร์ที่ปักหมุด และพื้นที่ทำงานไว้สำหรับครั้งถัดไปหรือไม่
#endif
#if LangVi
vi.KeepSettings=Giữ lại cài đặt Arke, các thư mục đã ghim và không gian làm việc cho lần sau?
#endif
#if LangIt
it.KeepSettings=Mantenere le impostazioni di Arke, le cartelle fissate e le aree di lavoro per la prossima volta?
#endif
#if LangPl
pl.KeepSettings=Zachować ustawienia Arke, przypięte foldery i obszary robocze na następny raz?
#endif
#if LangUk
uk.KeepSettings=Зберегти параметри Arke, закріплені папки та робочі області на наступний раз?
#endif
#if LangSk
sk.KeepSettings=Ponechať nastavenia Arke, pripnuté priečinky a pracovné priestory na budúce?
#endif
#if LangCs
cs.KeepSettings=Ponechat nastavení Arke, připnuté složky a pracovní prostory pro příště?
#endif

[Tasks]
; Shortcuts are made on a first install only (`Updating`, #1712): Setup would otherwise tick this
; again as the last install left it and bring back a shortcut the user deleted or moved.
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "arke.exe.new"; Flags: ignoreversion; AfterInstall: PutNewIn

[UninstallDelete]
; Setup only knows arke.exe.new.
Type: files; Name: "{app}\arke.exe"
Type: files; Name: "{app}\arke.exe.kept*"

[Icons]
; The installed copy's AppUserModelID (`crates/platform/src/windows/app_id.rs`): pinned from
; these, Arke shares the taskbar button of its windows (#589).
; An update makes none (`Updating`): one the user deleted stays deleted, one they moved stays where
; it is, and one that is there isn't touched (it points at the same arke.exe).
Name: "{autoprograms}\Arke"; Filename: "{app}\arke.exe"; AppUserModelID: "Koimsurai.Arke"; Check: IsFirstInstall
Name: "{autodesktop}\Arke"; Filename: "{app}\arke.exe"; AppUserModelID: "Koimsurai.Arke"; Tasks: desktopicon; Check: IsFirstInstall

[Registry]
; All users only (#451): "Open folders in Arke" points folders at Arke's COM class from HKCU, but a
; program running as administrator doesn't read per-user COM classes, so it got "Class not
; registered". The class in HKLM lets it reach Arke; RunAs "Interactive User" makes COM start
; arke.exe as the signed-in user, never as administrator. On its own (the setting off) nothing uses
; it. Uninstalling deletes both keys.
Root: HKLM; Subkey: "Software\Classes\CLSID\{{8F3B6C21-4E7A-4D2B-9C5E-A1D04F7E3340}"; ValueType: string; ValueName: ""; ValueData: "Arke"; Flags: uninsdeletekey; Check: IsAdminInstallMode
Root: HKLM; Subkey: "Software\Classes\CLSID\{{8F3B6C21-4E7A-4D2B-9C5E-A1D04F7E3340}"; ValueType: string; ValueName: "AppID"; ValueData: "{{8F3B6C21-4E7A-4D2B-9C5E-A1D04F7E3340}"; Check: IsAdminInstallMode
Root: HKLM; Subkey: "Software\Classes\CLSID\{{8F3B6C21-4E7A-4D2B-9C5E-A1D04F7E3340}\LocalServer32"; ValueType: string; ValueName: ""; ValueData: """{app}\arke.exe"""; Check: IsAdminInstallMode
Root: HKLM; Subkey: "Software\Classes\AppID\{{8F3B6C21-4E7A-4D2B-9C5E-A1D04F7E3340}"; ValueType: string; ValueName: "RunAs"; ValueData: "Interactive User"; Flags: uninsdeletekey; Check: IsAdminInstallMode

[Run]
; Each Arke started here says so (`--from-setup`, and 0 in `--after-update 0`): it starts itself
; again through the desktop shell, or the programs it opens stay tied to Setup (#414).
Filename: "{app}\arke.exe"; Parameters: "--from-setup"; Description: "{cm:LaunchProgram,Arke}"; Flags: nowait postinstall skipifsilent runasoriginaluser
; After an update Arke reopens the tabs that were open (`--after-update`; 0: the old process is
; already gone, there is nothing to wait for).
Filename: "{app}\arke.exe"; Parameters: "--after-update 0"; Check: LaunchAfterUpdate; Flags: nowait runasoriginaluser
; Updated while Arke ran in the background with no window open: back in the background.
Filename: "{app}\arke.exe"; Parameters: "--from-setup --background"; Check: LaunchInBackground; Flags: nowait runasoriginaluser

[Code]
const
  UninstallKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{3593FF9D-559F-4CAF-98F5-21A310C846D4}_is1';
  { Setup's exit code when the old version is back although the files went in. }
  ExitPutBack = 100;

var
  KeepSettings: Boolean;
  { The program file, the name the old one gets, and the version Windows lists for it. }
  Exe, Kept, KeptVersion: String;
  { The new program file is in place and starts. }
  Installed: Boolean;
  { [Run] starts whatever arke.exe is there, the old one too. }
  StartedByRun: Boolean;
  { An Arke of this install mode is there already (set before anything is installed: Setup writes
    its own entry at the end). }
  Updating: Boolean;

function HasParam(Name: String): Boolean;
begin
  Result := Pos(Uppercase(Name), Uppercase(GetCmdTail)) > 0;
end;

{ For [Icons]: a Check names a function. }
function IsFirstInstall: Boolean;
begin
  Result := not Updating;
end;

{ An update has nothing to ask on the tasks page: its only task is a shortcut, and an update makes
  none. The page would offer the box ticked as the last install left it (#1712). }
function ShouldSkipPage(PageID: Integer): Boolean;
begin
  Result := (PageID = wpSelectTasks) and RegKeyExists(HKA, UninstallKey);
end;

{ Arke's updater passes /LAUNCH so the new version starts when the silent update is done. }
function LaunchAfterUpdate: Boolean;
begin
  Result := WizardSilent and HasParam('/LAUNCH') and not HasParam('/BACKGROUND');
end;

{ /LAUNCH /BACKGROUND: Arke ran in the background with no window, and goes back to that. }
function LaunchInBackground: Boolean;
begin
  Result := WizardSilent and HasParam('/LAUNCH') and HasParam('/BACKGROUND');
end;

{ Without the Ready page, the page before it starts the install: say so on its button. }
procedure CurPageChanged(CurPageID: Integer);
begin
  if CurPageID = wpSelectTasks then
    WizardForm.NextButton.Caption := SetupMessage(msgButtonInstall);
end;

{ What RenameFile does, which doesn't say why it failed. }
function MoveFile(From, Target: String): Integer;
external 'MoveFileW@kernel32.dll stdcall setuponly';

{ Renames a file, trying for up to 10 s: security software may have it open for a moment. The log
  says what Windows answered the last time it refused (#3043). }
function RenamePatiently(From, Target: String): Boolean;
var
  I: Integer;
  Error: Cardinal;
begin
  Error := 0;
  for I := 1 to 20 do
  begin
    Result := MoveFile(From, Target) <> 0;
    if Result then
      Break;
    Error := DLLGetLastError;
    Sleep(500);
  end;
  Log(Format('%s to %s: %d', [ExtractFileName(From), ExtractFileName(Target), Ord(Result)]));
  if Error <> 0 then
    Log(Format('  refused with error %d, %s', [Error, SysErrorMessage(Error)]));
end;

{ Gives `From` the name arke.exe, which is free. What keeps a file from being renamed may still let
  it be read: then a copy gets the name. }
function BecomeExe(From: String): Boolean;
begin
  Result := RenamePatiently(From, Exe);
  if Result then
    Exit;
  Result := FileCopy(From, Exe, True);
  Log(Format('%s copied to arke.exe: %d', [ExtractFileName(From), Ord(Result)]));
  if Result then
    DeleteFile(From);
end;

{ Frees the name arke.exe.kept. What an update before left there is deleted, or moved aside while
  something still runs from it; the next Arke that starts deletes those too
  (crates/app/src/update.rs, `clean_up_old`). }
procedure FreeKept;
var
  I: Integer;
begin
  for I := 1 to 99 do
    DeleteFile(Kept + IntToStr(I));
  if not FileExists(Kept) or DeleteFile(Kept) then
    Exit;
  for I := 1 to 99 do
    if not FileExists(Kept + IntToStr(I)) and RenameFile(Kept, Kept + IntToStr(I)) then
      Break;
end;

{ Puts the old program file back when there is none. Returns whether there is one now. }
function PutOldBack: Boolean;
begin
  Result := FileExists(Exe) or (FileExists(Kept) and BecomeExe(Kept));
end;

{ Deletes `Key`\command when it starts this program file, and the keys above it once they are
  empty (an empty one hides Windows' own), up to but not including `Top`. }
function HandBack(Key, Top: String): Boolean;
var
  Command: String;
begin
  Result := False;
  if not RegQueryStringValue(HKCU, Key + '\command', '', Command) then
    Exit;
  if Pos(Lowercase('"' + Exe + '"'), Lowercase(Command)) <> 1 then
    Exit;
  Result := True;
  RegDeleteKeyIncludingSubkeys(HKCU, Key + '\command');
  while (CompareText(Key, Top) <> 0) and RegDeleteKeyIfEmpty(HKCU, Key) do
    Key := ExtractFileDir(Key);
  Log('Handed back to File Explorer: ' + Key);
end;

{ Removes the copy of Windows' "Open in new window" that Arke gives a place Win+E opens
  (home_specs in crates/core/src/folder_handler.rs), when it is still exactly that. Anything else
  in the key leaves all of it: it runs File Explorer as it is, and a key with no command would not
  (#2539). }
procedure HandBackHome(Clsid: String);
var
  Key, Text: String;
  Flags: Cardinal;
  Values, Keys: TArrayOfString;
begin
  Key := 'Software\Classes\CLSID\' + Clsid + '\shell\opennewwindow';
  if not RegGetValueNames(HKCU, Key, Values) or (GetArrayLength(Values) <> 3) then
    Exit;
  if not RegGetSubkeyNames(HKCU, Key, Keys) or (GetArrayLength(Keys) <> 1) then
    Exit;
  if not RegQueryDWordValue(HKCU, Key, 'LaunchExplorerFlags', Flags) or (Flags <> 1) then
    Exit;
  if not RegQueryStringValue(HKCU, Key, 'OnlyInBrowserWindow', Text) or (Text <> '') then
    Exit;
  if not RegQueryStringValue(HKCU, Key, 'MultiSelectModel', Text) or (Text <> 'Document') then
    Exit;
  if not RegGetValueNames(HKCU, Key + '\command', Values) or (GetArrayLength(Values) <> 1) then
    Exit;
  if not RegGetSubkeyNames(HKCU, Key + '\command', Keys) or (GetArrayLength(Keys) <> 0) then
    Exit;
  if not RegQueryStringValue(HKCU, Key + '\command', 'DelegateExecute', Text)
    or (CompareText(Text, '{11dbb47c-a525-400b-9e80-a54615a090c0}') <> 0) then
    Exit;
  RegDeleteKeyIncludingSubkeys(HKCU, Key);
  repeat
    Key := ExtractFileDir(Key);
  until (CompareText(Key, 'Software\Classes\CLSID') = 0) or not RegDeleteKeyIfEmpty(HKCU, Key);
end;

{ No Arke is left to open folders with: File Explorer opens them again, and Win+E. What
  `arke --restore-explorer` does, for when there is no program to run
  (crates/core/src/folder_handler.rs). The setting and Arke's own record of what was there before
  stay, so an Arke installed later takes folders over again. }
procedure HandFoldersBack;
var
  Opened, NewWindow: Boolean;
begin
  Opened := HandBack('Software\Classes\Folder\shell\open', 'Software\Classes\Folder');
  HandBack('Software\Classes\Folder\shell\explore', 'Software\Classes\Folder');
  NewWindow := HandBack('Software\Classes\Folder\shell\opennewwindow', 'Software\Classes\Folder');
  HandBack('Software\Classes\CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\shell\opennewwindow',
    'Software\Classes\CLSID');
  { These name no program: only beside verbs that were this install's, as another install may
    still want them. }
  if not (Opened or NewWindow) then
    Exit;
  HandBackHome('{679f85cb-0220-4080-b29b-5540cc05aab6}');
  HandBackHome('{f874310e-b6b7-47dc-bc84-b9e6b38f5903}');
  HandBackHome('{20D04FE0-3AEA-1069-A2D8-08002B30309D}');
end;

{ Ask a running Arke to quit. Nothing happens when none is running. }
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code: Integer;
begin
  Result := '';
  Exe := ExpandConstant('{app}\arke.exe');
  Kept := Exe + '.kept';
  Updating := RegKeyExists(HKA, UninstallKey);
  if not RegQueryStringValue(HKA, UninstallKey, 'DisplayVersion', KeptVersion) then
    KeptVersion := '';
  if FileExists(Exe) then
  begin
    { Returns once Arke is gone (up to 10 s). What still runs keeps the old file. }
    Exec(Exe, '--quit', '', SW_HIDE, ewWaitUntilTerminated, Code);
  end
  else if FileExists(Kept) then
    { The last update left Arke running under this name (AfterFailure). }
    Exec(Kept, '--quit', '', SW_HIDE, ewWaitUntilTerminated, Code);
end;

{ The new program file is there as arke.exe.new (before [Run]): it takes the place of the old one if
  it starts, which security software may prevent. On a first install there is nothing to lose. }
procedure PutNewIn;
var
  New: String;
  Code: Integer;
begin
  StartedByRun := True;
  New := Exe + '.new';
  if Exec(New, '--version', '', SW_HIDE, ewWaitUntilTerminated, Code) and (Code = 0)
    or not FileExists(Exe) and not FileExists(Kept) then
  begin
    if not FileExists(Exe) then
      Installed := BecomeExe(New)
    else
    begin
      FreeKept;
      Installed := RenamePatiently(Exe, Kept) and BecomeExe(New);
    end;
  end
  else
    Log(Format('The new version does not start: %d', [Code]));
  if Installed then
    Exit;
  PutOldBack;
  DeleteFile(New);
  { By hand: the last page says Arke was installed. }
  if not WizardSilent then
    MsgBox(SetupMessage(msgSetupAborted), mbError, MB_OK);
end;

{ What is done after a failure, with the old version back or not. }
procedure AfterFailure(Back: Boolean);
var
  Code: Integer;
  Source, Arguments: String;
  KeptRuns: Boolean;
begin
  { The old version has no name to be started by, but is there: it is started as it is, and takes
    its name back once it can (`take_name_back` in Arke). }
  KeptRuns := not Back and FileExists(Kept);
  { Arke would find the download again and put it in by itself, over and over. The file itself is
    in use while Setup runs. }
  Source := ExpandConstant('{srcexe}');
  if Pos('\arke\updates\', Lowercase(Source)) > 0 then
  begin
    DeleteFile(Source + '.failed');
    RenameFile(Source + '.minisig', Source + '.failed');
  end;
  { Windows' list of apps got the new version's number when the files went in. }
  if (Back or KeptRuns) and (KeptVersion <> '') then
    RegWriteStringValue(HKA, UninstallKey, 'DisplayVersion', KeptVersion);
  if not Back then
    HandFoldersBack;
  if KeptRuns or (not StartedByRun and Back and WizardSilent and HasParam('/LAUNCH')) then
  begin
    Arguments := '--after-update 0';
    if HasParam('/BACKGROUND') then
      Arguments := '--from-setup --background';
    if KeptRuns then
    begin
      if not ExecAsOriginalUser(Kept, Arguments, '', SW_SHOWNORMAL, ewNoWait, Code) then
        Log(Format('arke.exe.kept does not start: %d', [Code]));
    end
    else
      ExecAsOriginalUser(Exe, Arguments, '', SW_SHOWNORMAL, ewNoWait, Code);
  end;
  Log(Format('Arke was not installed. The version from before is there: %d, as arke.exe.kept: %d', [Ord(Back), Ord(KeptRuns)]));
  if DirExists(ExpandConstant('{localappdata}\Arke')) then
    FileCopy(ExpandConstant('{log}'), ExpandConstant('{localappdata}\Arke\setup-failed.log'), False);
end;

{ The last thing Setup does, after a failure and a cancel too. }
procedure DeinitializeSetup;
var
  Back: Boolean;
begin
  if Exe = '' then
    Exit;
  { Looked at again: the new one may be gone by now, before or after [Run] tried to start it. }
  if not FileExists(Exe) then
  begin
    Installed := False;
    StartedByRun := False;
  end;
  Back := PutOldBack;
  { Stays while something still runs from it. }
  if Installed and Back then
    DeleteFile(Kept);
  if not Installed or not Back then
    AfterFailure(Back);
end;

function GetCustomSetupExitCode: Integer;
begin
  Result := 0;
  if not Installed or not FileExists(Exe) then
    Result := ExitPutBack;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Params: String;
  Code, I: Integer;
begin
  if CurUninstallStep = usUninstall then
  begin
    if HasParam('/KEEPSETTINGS') then
      KeepSettings := True
    else if HasParam('/REMOVESETTINGS') then
      KeepSettings := False
    else if UninstallSilent then
      KeepSettings := True
    else
      KeepSettings := MsgBox(CustomMessage('KeepSettings'), mbConfirmation, MB_YESNO) = IDYES;
    Params := '--uninstall --quiet';
    if KeepSettings then
      Params := Params + ' --keep-settings';
    Exec(ExpandConstant('{app}\arke.exe'), Params, '', SW_HIDE, ewWaitUntilTerminated, Code);
    { Arke has quit, but Windows may hold its exe a moment longer: wait until it can go. }
    for I := 1 to 30 do
    begin
      if not FileExists(ExpandConstant('{app}\arke.exe')) then
        Break;
      if DeleteFile(ExpandConstant('{app}\arke.exe')) then
        Break;
      Sleep(500);
    end;
  end;
  { There was no arke.exe to undo it (#1723): folders would stay with a program that is gone. }
  if CurUninstallStep = usPostUninstall then
  begin
    Exe := ExpandConstant('{app}\arke.exe');
    if not FileExists(Exe) then
      HandFoldersBack;
  end;
end;
