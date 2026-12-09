[Version]
Class=IEXPRESS
SEDVersion=3
[Options]
PackagePurpose=InstallApp
ShowInstallProgramWindow=0
HideExtractAnimation=1
UseLongFileName=1
InsideCompressed=0
CAB_FixedSize=0
CAB_ResvCodeSigning=0
RebootMode=N
InstallPrompt=%InstallPrompt%
DisplayLicense=%DisplayLicense%
FinishMessage=%FinishMessage%
TargetName=%TargetName%
FriendlyName=%FriendlyName%
AppLaunched=%AppLaunched%
PostInstallCmd=%PostInstallCmd%
AdminQuietInstCmd=%AdminQuietInstCmd%
UserQuietInstCmd=%UserQuietInstCmd%
SourceFiles=SourceFiles
[Strings]
InstallPrompt=
DisplayLicense=
FinishMessage=fork_jam installed. Shortcut is on the desktop and in the Start menu.
TargetName=C:\Users\PC\Documents\Kimi\Workspaces\fork_repetition\installer\output\fork_jam_setup_0.1.0.exe
FriendlyName=fork_jam 0.1.0
AppLaunched=cmd /c install.bat
PostInstallCmd=<None>
AdminQuietInstCmd=cmd /c install.bat
UserQuietInstCmd=cmd /c install.bat
FILE0="fork_jam.exe"
FILE1="jam-server.exe"
FILE2="icon.ico"
FILE3="logo.jpg"
FILE4="README.md"
FILE5="install.bat"
FILE6="uninstall.bat"
FILE7="install.ps1"
FILE8="uninstall.ps1"
FILE9="audio-interfaces.md"
[SourceFiles]
SourceFiles0=C:\Users\PC\Documents\Kimi\Workspaces\fork_repetition\installer\package\
SourceFiles1=C:\Users\PC\Documents\Kimi\Workspaces\fork_repetition\installer\package\docs\
[SourceFiles0]
%FILE0%=
%FILE1%=
%FILE2%=
%FILE3%=
%FILE4%=
%FILE5%=
%FILE6%=
%FILE7%=
%FILE8%=
[SourceFiles1]
%FILE9%=
