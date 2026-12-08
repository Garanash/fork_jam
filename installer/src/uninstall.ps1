# fork_jam uninstaller: removes files and shortcuts.
$dest = Join-Path $env:LOCALAPPDATA "Programs\fork_jam"

Remove-Item -Force "$env:USERPROFILE\Desktop\fork_jam.lnk" -ErrorAction SilentlyContinue
Remove-Item -Recurse -Force "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\fork_jam" -ErrorAction SilentlyContinue

Set-Location $env:TEMP
Remove-Item -Recurse -Force $dest -ErrorAction SilentlyContinue

Write-Host "fork_jam uninstalled."
