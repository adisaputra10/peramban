; Peramban Web installer: per user, no administrator rights.
; Build: iscc /DAppVersion=0.3.1 /DX64Exe=<path> [/DArm64Exe=<path>] packaging\windows\setup.iss
#ifndef AppVersion
  #error Pass /DAppVersion=x.y.z
#endif
#ifndef X64Exe
  #define X64Exe "..\..\target\release\rustchrome.exe"
#endif

[Setup]
AppId={{6E0B6B0C-6C0E-4C54-9C0B-7B5D0E6F8A21}
AppName=Peramban Web
AppVersion={#AppVersion}
AppPublisher=adisaputra10
AppPublisherURL=https://github.com/adisaputra10/peramban
DefaultDirName={localappdata}\Programs\Peramban Web
DisableProgramGroupPage=yes
DisableDirPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible or arm64
ArchitecturesInstallIn64BitMode=x64compatible or arm64
MinVersion=10.0.17763
; Created by the browser itself: setup asks to close it before replacing files.
AppMutex=Local\RustChrome.SingleInstance.v1
SetupIconFile=..\..\crates\rc-windows\assets\rustchrome.ico
UninstallDisplayIcon={app}\PerambanWeb.exe
LicenseFile=..\..\LICENSE
OutputDir=..\..\dist
OutputBaseFilename=PerambanWeb-Setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern

[Tasks]
Name: desktopicon; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[Files]
#ifdef Arm64Exe
Source: "{#Arm64Exe}"; DestDir: "{app}"; DestName: "PerambanWeb.exe"; Check: IsArm64; Flags: ignoreversion
Source: "{#X64Exe}"; DestDir: "{app}"; DestName: "PerambanWeb.exe"; Check: not IsArm64; Flags: ignoreversion
#else
Source: "{#X64Exe}"; DestDir: "{app}"; DestName: "PerambanWeb.exe"; Flags: ignoreversion
#endif
Source: "..\..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Peramban Web"; Filename: "{app}\PerambanWeb.exe"; WorkingDir: "{win}"
Name: "{autodesktop}\Peramban Web"; Filename: "{app}\PerambanWeb.exe"; WorkingDir: "{win}"; Tasks: desktopicon

[Run]
Filename: "{app}\PerambanWeb.exe"; Description: "{cm:LaunchProgram,Peramban Web}"; Flags: nowait postinstall skipifsilent

; Bookmarks and settings in %LOCALAPPDATA%\RustChrome are kept on uninstall.

[Code]
const
  RuntimeKey = 'Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}';

function HasRuntime: Boolean;
var
  V: String;
begin
  Result :=
    (RegQueryStringValue(HKLM, 'SOFTWARE\WOW6432Node\' + RuntimeKey, 'pv', V) and (V <> '') and (V <> '0.0.0.0')) or
    (RegQueryStringValue(HKLM, 'SOFTWARE\' + RuntimeKey, 'pv', V) and (V <> '') and (V <> '0.0.0.0')) or
    (RegQueryStringValue(HKCU, 'Software\' + RuntimeKey, 'pv', V) and (V <> '') and (V <> '0.0.0.0'));
end;

// Windows 11 ships the WebView2 Runtime; older Windows 10 may not have it.
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code: Integer;
begin
  Result := '';
  if HasRuntime then
    exit;
  try
    DownloadTemporaryFile('https://go.microsoft.com/fwlink/p/?LinkId=2124703', 'WebView2Setup.exe', '', nil);
  except
    Result := 'Peramban Web needs the Microsoft WebView2 Runtime, and it could not be downloaded: ' + GetExceptionMessage;
    exit;
  end;
  if not Exec(ExpandConstant('{tmp}\WebView2Setup.exe'), '/silent /install', '', SW_HIDE, ewWaitUntilTerminated, Code) or not HasRuntime then
    Result := 'The Microsoft WebView2 Runtime could not be installed (code ' + IntToStr(Code) + ').';
end;
