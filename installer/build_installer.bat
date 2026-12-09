@echo off
REM Сборка установщика fork_jam (Windows, IExpress — встроен в ОС).
REM Перед запуском соберите release: cargo build --release --workspace
cd /d "%~dp0"

if not exist package mkdir package
if not exist output mkdir output
REM IExpress может зависнуть на диалоге перезаписи — чистим вывод заранее
del /q output\fork_jam_setup_0.1.0.exe 2>nul

copy /y "..\target\release\fork_jam.exe" package\ >nul || (echo ОШИБКА: нет target\release\fork_jam.exe & exit /b 1)
copy /y "..\target\release\jam-server.exe" package\ >nul || (echo ОШИБКА: нет target\release\jam-server.exe & exit /b 1)
copy /y "..\assets\icon.ico" package\ >nul
copy /y "..\assets\logo.jpg" package\ >nul
copy /y "..\README.md" package\ >nul
if not exist package\docs mkdir package\docs
copy /y "..\docs\audio-interfaces.md" package\docs\ >nul
copy /y src\install.bat package\ >nul
copy /y src\install.ps1 package\ >nul
copy /y src\uninstall.bat package\ >nul
copy /y src\uninstall.ps1 package\ >nul

REM IExpress — GUI-приложение, его код возврата недостоверен:
REM проверяем результат по факту наличия файла.
"%SystemRoot%\System32\iexpress.exe" /N /Q "%~dp0fork_jam.sed"
if not exist output\fork_jam_setup_0.1.0.exe (echo ОШИБКА: установщик не собран & exit /b 1)

echo.
echo Готово: output\fork_jam_setup_0.1.0.exe
