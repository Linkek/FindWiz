#ifndef Version
  #error Version is required
#endif
#ifndef BinaryDir
  #error BinaryDir is required
#endif
#ifndef DistDir
  #error DistDir is required
#endif
#ifndef NoticesDir
  #error NoticesDir is required
#endif

[Setup]
AppId={{FC613F00-6C59-4575-8CEC-157B9C1D8964}
AppName=FindWiz
AppVersion={#Version}
AppPublisher=FindWiz contributors
AppPublisherURL=https://linkek.github.io/FindWiz/
AppSupportURL=https://github.com/Linkek/FindWiz/issues
AppUpdatesURL=https://github.com/Linkek/FindWiz/releases
DefaultDirName={localappdata}\Programs\FindWiz
DisableDirPage=yes
DisableProgramGroupPage=yes
DisableWelcomePage=no
UninstallDisplayIcon={app}\findwiz.exe
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
ChangesEnvironment=yes
CloseApplications=yes
RestartApplications=no
SetupIconFile=..\..\assets\findwiz.ico
OutputDir={#DistDir}
OutputBaseFilename=findwiz-windows-x64-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern

[Files]
Source: "{#BinaryDir}\findwiz.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinaryDir}\findwiz-cli.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinaryDir}\fwz.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#NoticesDir}\THIRD-PARTY-NOTICES.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#NoticesDir}\COPYRIGHT-library.html"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\FindWiz"; Filename: "{app}\findwiz.exe"; WorkingDir: "{app}"; AppUserModelID: "io.github.linkek.findwiz"

[Run]
Filename: "{app}\findwiz.exe"; Description: "Open FindWiz"; Flags: nowait postinstall skipifsilent

[Code]
const
  EnvKey = 'Environment';
  InstallKey = 'Software\FindWiz\Installer';
  PathEntryName = 'OwnedPathEntry';
  PathAbsentName = 'OriginalPathAbsent';
  RunKey = 'Software\Microsoft\Windows\CurrentVersion\Run';
  AppIdentity = 'io.github.linkek.findwiz';

function PopPathEntry(var Entries: String): String;
var
  Separator: Integer;
begin
  Separator := Pos(';', Entries);
  if Separator > 0 then begin
    Result := Copy(Entries, 1, Separator - 1);
    Delete(Entries, 1, Separator);
  end else begin
    Result := Entries;
    Entries := '';
  end;
end;

function ComparablePath(Entry: String): String;
begin
  Entry := Trim(Entry);
  if Length(Entry) >= 2 then
    if (Entry[1] = '"') and (Entry[Length(Entry)] = '"') then
      Entry := Copy(Entry, 2, Length(Entry) - 2);
  Result := RemoveBackslashUnlessRoot(Entry);
end;

procedure AddToUserPath;
var
  AppDir, UserPath, Remaining, Entry: String;
  OriginalPathAbsent: Boolean;
begin
  AppDir := ExpandConstant('{app}');
  OriginalPathAbsent := not RegValueExists(HKCU, EnvKey, 'Path');
  if not RegQueryStringValue(HKCU, EnvKey, 'Path', UserPath) then
    UserPath := '';
  Remaining := UserPath;
  while Remaining <> '' do begin
    Entry := PopPathEntry(Remaining);
    if CompareText(ComparablePath(Entry), ComparablePath(AppDir)) = 0 then
      Exit;
  end;

  if UserPath <> '' then
    UserPath := UserPath + ';';
  if OriginalPathAbsent and
    not RegWriteDWordValue(HKCU, InstallKey, PathAbsentName, 1) then
    RaiseException('Could not record that the original user PATH was absent.');
  if not RegWriteStringValue(HKCU, InstallKey, PathEntryName, AppDir) then begin
    RegDeleteValue(HKCU, InstallKey, PathAbsentName);
    RaiseException('Could not record the FindWiz user PATH entry.');
  end;
  if not RegWriteStringValue(HKCU, EnvKey, 'Path', UserPath + AppDir) then begin
    RegDeleteValue(HKCU, InstallKey, PathEntryName);
    RegDeleteValue(HKCU, InstallKey, PathAbsentName);
    RaiseException('Could not add FindWiz to the user PATH.');
  end;
end;

procedure RemoveFromUserPath;
var
  AppDir, UserPath: String;
  EntryStart, EntryLength: Integer;
begin
  if not RegQueryStringValue(HKCU, InstallKey, PathEntryName, AppDir) then
    Exit;
  if RegQueryStringValue(HKCU, EnvKey, 'Path', UserPath) then begin
    EntryStart := Pos(';' + LowerCase(AppDir) + ';', ';' + LowerCase(UserPath) + ';');
    EntryLength := Length(AppDir);
    if EntryStart > 0 then begin
      if EntryStart > 1 then
        Delete(UserPath, EntryStart - 1, EntryLength + 1)
      else
        Delete(UserPath, EntryStart, EntryLength + 1);
      if (UserPath = '') and RegValueExists(HKCU, InstallKey, PathAbsentName) then begin
        if not RegDeleteValue(HKCU, EnvKey, 'Path') then
          RaiseException('Could not restore the original user environment.');
      end else if not RegWriteStringValue(HKCU, EnvKey, 'Path', UserPath) then
        RaiseException('Could not remove FindWiz from the user PATH.');
    end;
  end;
  RegDeleteValue(HKCU, InstallKey, PathEntryName);
  RegDeleteValue(HKCU, InstallKey, PathAbsentName);
  RegDeleteKeyIfEmpty(HKCU, InstallKey);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ExistingPath: String;
begin
  Result := '';
  if Pos(';', ExpandConstant('{app}')) > 0 then
    Result := 'Install FindWiz in a folder whose path does not contain a semicolon.'
  else if RegValueExists(HKCU, EnvKey, 'Path') and
    not RegQueryStringValue(HKCU, EnvKey, 'Path', ExistingPath) then
    Result := 'The existing user PATH is not a readable string.';
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
    AddToUserPath;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  StartupCommand: String;
begin
  if CurUninstallStep = usUninstall then begin
    RemoveFromUserPath;
    if RegQueryStringValue(HKCU, RunKey, AppIdentity, StartupCommand) then
      if CompareText(StartupCommand, '"' + ExpandConstant('{app}\findwiz.exe') + '" --background') = 0 then
        RegDeleteValue(HKCU, RunKey, AppIdentity);
  end;
end;
