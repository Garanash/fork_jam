# fork_jam per-user installer (no admin rights needed).
$ErrorActionPreference = "Stop"

$dest = Join-Path $env:LOCALAPPDATA "Programs\fork_jam"
$src  = Split-Path -Parent $MyInvocation.MyCommand.Path

New-Item -ItemType Directory -Force -Path $dest | Out-Null
foreach ($f in @("fork_jam.exe", "jam-server.exe", "icon.ico", "logo.jpg", "README.md", "uninstall.bat", "uninstall.ps1")) {
    Copy-Item -Force (Join-Path $src $f) $dest
}
New-Item -ItemType Directory -Force -Path (Join-Path $dest "docs") | Out-Null
Copy-Item -Force (Join-Path $src "docs\audio-interfaces.md") (Join-Path $dest "docs\audio-interfaces.md")

$exe = Join-Path $dest "fork_jam.exe"
$ico = Join-Path $dest "icon.ico"
$ws  = New-Object -ComObject WScript.Shell

# Desktop shortcut
$s = $ws.CreateShortcut("$env:USERPROFILE\Desktop\fork_jam.lnk")
$s.TargetPath = $exe
$s.IconLocation = $ico
$s.WorkingDirectory = $dest
$s.Save()

# Start menu shortcuts
$sm = "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\fork_jam"
New-Item -ItemType Directory -Force -Path $sm | Out-Null
$s2 = $ws.CreateShortcut("$sm\fork_jam.lnk")
$s2.TargetPath = $exe
$s2.IconLocation = $ico
$s2.Save()
$s3 = $ws.CreateShortcut("$sm\Uninstall fork_jam.lnk")
$s3.TargetPath = Join-Path $dest "uninstall.bat"
$s3.Save()

Write-Host ""
Write-Host "fork_jam installed to $dest"
Write-Host "Desktop and Start Menu shortcuts created."
