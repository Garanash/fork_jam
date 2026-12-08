@echo off
chcp 65001 >nul
REM Открывает порты JamSpace в брандмауэре Windows.
REM ВАЖНО: запустить ОТ ИМЕНИ АДМИНИСТРАТОРА (ПКМ -> Запуск от имени администратора).

netsh advfirewall firewall add rule name="JamSpace HTTP 8080" dir=in action=allow protocol=TCP localport=8080
netsh advfirewall firewall add rule name="JamSpace Media UDP 9000" dir=in action=allow protocol=UDP localport=9000

echo.
echo Порты открыты: TCP 8080 (REST/WebSocket), UDP 9000 (аудио/видео).
echo Клиенты в локальной сети подключаются к http://192.168.31.245:8080
pause
