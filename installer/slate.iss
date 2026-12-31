; Slate's installer: a normal Windows setup wizard, for the current user, with no admin rights.
;
; Build it with scripts/package-windows.ps1, which passes the version and the built exe:
;   ISCC.exe /DAppVersion=1.0.0 /DSourceExe=..\target\release\slate.exe installer\slate.iss
;
; Slate offers itself for text and code files: it shows up in "Open with" and in Settings →
; Default apps, but never takes a file type over. Windows only lets the user choose a default.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
; Windows wants plain numbers for the Setup file's own version: "1.2.1" for "1.2.1-trial.1".
#ifndef AppNumbers
  #define AppNumbers AppVersion
#endif
#ifndef SourceExe
  #define SourceExe "..\target\release\slate.exe"
#endif

#define AppName "Slate"
#define AppExe "slate.exe"
#define ProgId "Slate.File"

[Setup]
; Never change this: Windows knows the installed app by it, for upgrades and uninstalling.
AppId={{B3E5C1A2-7F4D-4C8E-9A61-2D8F5E0B7C39}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher=Beroris
AppPublisherURL=https://github.com/Beroris/slate
AppSupportURL=https://github.com/Beroris/slate/issues
AppComments=A fast, lightweight notes app and text editor.
VersionInfoVersion={#AppNumbers}
VersionInfoDescription={#AppName} Setup
PrivilegesRequired=lowest
DefaultDirName={localappdata}\Programs\{#AppName}
DisableDirPage=yes
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
DisableWelcomePage=no
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppName}
SetupIconFile=..\platforms\windows\res\slate.ico
WizardStyle=modern
WizardSizePercent=100
WizardSmallImageFile=..\assets\icon.png
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
Compression=lzma2/max
SolidCompression=yes
OutputDir=..\dist
OutputBaseFilename=Slate-{#AppVersion}-Setup
; Explorer is told to pick up the new "Open with" entries.
ChangesAssociations=yes
; Slate is closed by the code below, so Windows' "close these apps" page isn't needed.
CloseApplications=no
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "contextmenu"; Description: "Add ""Open with Slate"" when right-clicking any file"; GroupDescription: "Options:"
Name: "autostart"; Description: "Start {#AppName} when I sign in"; GroupDescription: "Options:"; Flags: unchecked
Name: "desktopicon"; Description: "Put a shortcut on the desktop"; GroupDescription: "Options:"; Flags: unchecked

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "{#AppExe}"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"; Comment: "Notes and text files"
; An update leaves the desktop as the user has it.
Name: "{userdesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Comment: "Notes and text files"; Tasks: desktopicon; Check: not IsUpdate

[Registry]
; The file type Slate offers for text files: its name, icon and how to open one. The icon is a
; page with a small Slate badge (resource 2 in the exe), not the app icon itself.
Root: HKCU; Subkey: "Software\Classes\{#ProgId}"; ValueType: string; ValueData: "Text file"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\{#ProgId}\DefaultIcon"; ValueType: string; ValueData: """{app}\{#AppExe}"",-2"
Root: HKCU; Subkey: "Software\Classes\{#ProgId}\shell\open\command"; ValueType: string; ValueData: """{app}\{#AppExe}"" ""%1"""
; Slate as an application, so "Open with" can list it for any file the user picks it for.
Root: HKCU; Subkey: "Software\Classes\Applications\{#AppExe}"; ValueType: string; ValueName: "FriendlyAppName"; ValueData: "{#AppName}"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Applications\{#AppExe}\DefaultIcon"; ValueType: string; ValueData: """{app}\{#AppExe}"",0"
Root: HKCU; Subkey: "Software\Classes\Applications\{#AppExe}\shell\open\command"; ValueType: string; ValueData: """{app}\{#AppExe}"" ""%1"""
; Settings → Default apps → Slate.
Root: HKCU; Subkey: "Software\Slate"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Slate\Capabilities"; ValueType: string; ValueName: "ApplicationName"; ValueData: "{#AppName}"
Root: HKCU; Subkey: "Software\Slate\Capabilities"; ValueType: string; ValueName: "ApplicationDescription"; ValueData: "A fast, lightweight notes app and text editor."
Root: HKCU; Subkey: "Software\Slate\Capabilities"; ValueType: string; ValueName: "ApplicationIcon"; ValueData: """{app}\{#AppExe}"",0"
Root: HKCU; Subkey: "Software\RegisteredApplications"; ValueType: string; ValueName: "{#AppName}"; ValueData: "Software\Slate\Capabilities"; Flags: uninsdeletevalue
; "Open with Slate" on every file's right-click menu, for files with odd or no extensions.
Root: HKCU; Subkey: "Software\Classes\*\shell\Slate"; ValueType: string; ValueData: "Open with Slate"; Tasks: contextmenu; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\*\shell\Slate"; ValueType: string; ValueName: "Icon"; ValueData: """{app}\{#AppExe}"",0"; Tasks: contextmenu
Root: HKCU; Subkey: "Software\Classes\*\shell\Slate\command"; ValueType: string; ValueData: """{app}\{#AppExe}"" ""%1"""; Tasks: contextmenu
; The same entry Slate's own "Start Slate when I sign in" writes, so the two agree. An update
; leaves it as Slate's own switch last set it.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "{#AppName}"; ValueData: """{app}\{#AppExe}"" --minimized"; Tasks: autostart; Flags: uninsdeletevalue; Check: not IsUpdate

[Run]
Filename: "{app}\{#AppExe}"; Description: "Start {#AppName} now"; Flags: postinstall nowait skipifsilent
; Slate started this update and closed for it, so it comes back when it's done.
Filename: "{app}\{#AppExe}"; Parameters: "--updated"; Flags: nowait; Check: IsUpdate
Filename: "ms-settings:defaultapps?registeredAppUser={#AppName}"; Description: "Choose which files open in {#AppName}"; Flags: postinstall shellexec nowait skipifsilent unchecked

[UninstallDelete]
Type: dirifempty; Name: "{app}"
; The preview's browser cache: nothing of the user's is in it.
Type: filesandordirs; Name: "{localappdata}\{#AppName}\preview"
Type: filesandordirs; Name: "{localappdata}\{#AppName}\preview-offline"
Type: dirifempty; Name: "{localappdata}\{#AppName}"

[Code]
const
  { The file types Slate offers to open. They're added to each type's "Open with" list and to
    Slate's entry in Default apps; nothing else about the type changes. }
  Extensions =
    'txt,text,md,markdown,mdown,mkd,log,out,csv,tsv,json,jsonc,json5,xml,xaml,svg,plist,resx,' +
    'yaml,yml,toml,ini,cfg,conf,config,properties,inf,reg,env,editorconfig,gitignore,gitattributes,' +
    'html,htm,css,scss,less,js,mjs,cjs,jsx,ts,mts,cts,tsx,vue,svelte,' +
    'rs,c,h,cpp,cc,cxx,hpp,hh,hxx,cs,java,kt,kts,go,swift,dart,scala,zig,py,pyw,pyi,rb,r,lua,sql,' +
    'sh,bash,zsh,fish,ps1,psm1,psd1,bat,cmd,iss,manifest,csproj,vcxproj,props,targets,gradle,diff,patch';
  SlateKey = 'Software\Slate\Capabilities\FileAssociations';
  RunKey = 'Software\Microsoft\Windows\CurrentVersion\Run';

{ Slate runs Setup with /UPDATE when it updates itself. Setup then keeps every choice as it is,
  and starts Slate again at the end. }
function IsUpdate(): Boolean;
var
  I: Integer;
begin
  Result := False;
  for I := 1 to ParamCount do
    if CompareText(ParamStr(I), '/UPDATE') = 0 then
      Result := True;
end;

{ The extensions in the list, each with its dot. }
function ExtensionList(): TArrayOfString;
var
  Rest: String;
  Comma: Integer;
begin
  Rest := Extensions + ',';
  SetArrayLength(Result, 0);
  while Length(Rest) > 0 do
  begin
    Comma := Pos(',', Rest);
    SetArrayLength(Result, GetArrayLength(Result) + 1);
    Result[GetArrayLength(Result) - 1] := '.' + Copy(Rest, 1, Comma - 1);
    Delete(Rest, 1, Comma);
  end;
end;

procedure OfferForTypes();
var
  List: TArrayOfString;
  I: Integer;
begin
  List := ExtensionList();
  for I := 0 to GetArrayLength(List) - 1 do
  begin
    RegWriteStringValue(HKCU, 'Software\Classes\' + List[I] + '\OpenWithProgids', '{#ProgId}', '');
    RegWriteStringValue(HKCU, 'Software\Classes\Applications\{#AppExe}\SupportedTypes', List[I], '');
    RegWriteStringValue(HKCU, SlateKey, List[I], '{#ProgId}');
  end;
end;

procedure StopOfferingForTypes();
var
  List: TArrayOfString;
  I: Integer;
begin
  List := ExtensionList();
  for I := 0 to GetArrayLength(List) - 1 do
  begin
    RegDeleteValue(HKCU, 'Software\Classes\' + List[I] + '\OpenWithProgids', '{#ProgId}');
    { Only removes the key if Slate's was the last value in it. }
    RegDeleteKeyIfEmpty(HKCU, 'Software\Classes\' + List[I] + '\OpenWithProgids');
    RegDeleteKeyIfEmpty(HKCU, 'Software\Classes\' + List[I]);
  end;
end;

{ Asks every running Slate to save and close, so its exe can be replaced or removed. }
procedure QuitSlate();
var
  Code: Integer;
  I: Integer;
  Exe: String;
begin
  Exe := ExpandConstant('{app}\{#AppExe}');
  if FileExists(Exe) then
    Exec(Exe, '--quit', '', SW_HIDE, ewWaitUntilTerminated, Code);
  for I := 1 to 50 do
  begin
    if not CheckForMutexes('Local\Slate.Running') then
      Break;
    Sleep(100);
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  QuitSlate();
  Result := '';
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
  begin
    OfferForTypes();
    { Unticking an option on an upgrade takes it away, as it says. An update changes neither. }
    if not IsUpdate() and not WizardIsTaskSelected('contextmenu') then
      RegDeleteKeyIncludingSubkeys(HKCU, 'Software\Classes\*\shell\Slate');
    if not IsUpdate() and not WizardIsTaskSelected('autostart') then
      RegDeleteValue(HKCU, RunKey, '{#AppName}');
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
  begin
    QuitSlate();
    StopOfferingForTypes();
    RegDeleteValue(HKCU, RunKey, '{#AppName}');
  end;
  if (CurUninstallStep = usPostUninstall) and DirExists(ExpandConstant('{userappdata}\{#AppName}')) and not UninstallSilent() then
  begin
    if MsgBox('Also remove your Slate notes and settings?' #13#10#13#10 'Keep them if you might install Slate again. Your notes are in them.', mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
      DelTree(ExpandConstant('{userappdata}\{#AppName}'), True, True, True);
  end;
end;
