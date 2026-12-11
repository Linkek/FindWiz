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
  if (Length(Entry) >= 2) and (Entry[1] = '"') and
    (Entry[Length(Entry)] = '"') then
    Entry := Copy(Entry, 2, Length(Entry) - 2);
  Result := RemoveBackslashUnlessRoot(Entry);
end;

procedure AddToUserPath;
var
  AppDir, UserPath, Remaining, Entry: String;
begin
  AppDir := ExpandConstant('{app}');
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
  if not RegWriteStringValue(HKCU, InstallKey, PathEntryName, AppDir) then
    RaiseException('Could not record the FindWiz user PATH entry.');
  if not RegWriteExpandStringValue(HKCU, EnvKey, 'Path', UserPath + AppDir) then begin
    RegDeleteValue(HKCU, InstallKey, PathEntryName);
    RaiseException('Could not add FindWiz to the user PATH.');
  end;
end;

procedure RemoveFromUserPath;
var
  AppDir, UserPath, Token: String;
  StartIndex, EndIndex, EntryLength: Integer;
begin
  if not RegQueryStringValue(HKCU, InstallKey, PathEntryName, AppDir) then
    Exit;
  if RegQueryStringValue(HKCU, EnvKey, 'Path', UserPath) then begin
    StartIndex := 1;
    while StartIndex <= Length(UserPath) do begin
      EndIndex := StartIndex;
      while (EndIndex <= Length(UserPath)) and (UserPath[EndIndex] <> ';') do
        EndIndex := EndIndex + 1;
      EntryLength := EndIndex - StartIndex;
      Token := Copy(UserPath, StartIndex, EntryLength);
      if CompareText(Token, AppDir) = 0 then begin
        if StartIndex > 1 then
          Delete(UserPath, StartIndex - 1, EntryLength + 1)
        else
          Delete(UserPath, StartIndex, EntryLength + 1);
        if not RegWriteExpandStringValue(HKCU, EnvKey, 'Path', UserPath) then
          RaiseException('Could not remove FindWiz from the user PATH.');
        Break;
      end;
      StartIndex := EndIndex + 1;
    end;
  end;
  RegDeleteValue(HKCU, InstallKey, PathEntryName);
  RegDeleteKeyIfEmpty(HKCU, InstallKey);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
    AddToUserPath;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
    RemoveFromUserPath;
end;
