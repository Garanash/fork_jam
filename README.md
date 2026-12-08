# fork_jam — десктопное приложение для онлайн-репетиций

![logo](assets/logo.jpg)

Rust, минимальная задержка аудио: Opus (48 кГц, кадр 5 мс) поверх UDP через сервер-релей,
джиттер-буфер 15 мс на участника, захват/вывод через cpal (WASAPI, линейные входы звуковых карт).

## Структура

| Crate | Назначение |
|---|---|
| `crates/jam-core` | Протокол: DTO авторизации, WS-сообщения, бинарный формат UDP-пакетов (`JAM1`) |
| `crates/jam-audio` | Аудио-движок: захват (cpal) → Opus, джиттер-буферы, микшер, мониторинг, шина семплера/лупера |
| `crates/jam-server` | Сервер: REST (регистрация/логин/OAuth Google·Яндекс·VK), комнаты, WebSocket-управление, UDP-релея медиа |
| `crates/jam-client` | Десктопный клиент (egui): вход, комнаты, чат, видео, семплер (8 пэдов), лупер |
| `app` | Веб-клиент (React/TypeScript): общие аккаунты и комнаты, чат, браузерные аудио/видео, семплер и лупер |

## Веб-клиент

```bash
cd app
npm ci
npm run dev
```

Публичная версия открыта на `https://forkjam.ru`. Для локальной разработки откройте
`http://localhost:7100/`. Для сетевого звука используйте Chromium с WebCodecs.
Подробности и команды проверки — в `app/README.md`.

Публикация новой production-сборки на VPS с атомарным переключением релиза:

```bash
python deploy/publish_server.py
npm --prefix app run build
python deploy/publish_web.py
```

Перед публикацией сервера скрипт сохраняет SQLite и предыдущий бинарник, затем собирает
Linux release на VPS и перезапускает `jam-server`. Caddy раздаёт `app/dist` из
`/var/www/forkjam/current`; `/auth`, `/profile`, `/rooms`, `/invitations` и `/ws`
проксируются в `jam-server`. Конфигурация — `deploy/Caddyfile`.

## Сборка

```bash
export PATH="$PATH:/c/Users/PC/.cargo/bin"
# cmake из VS 2022 Build Tools нужен для сборки libopus:
export PATH="$PATH:/c/Program Files (x86)/Microsoft Visual Studio/2022/BuildTools/Common7/IDE/CommonExtensions/Microsoft/CMake/CMake/bin"
cargo build --release
```

## Запуск сервера

```bash
# обязательные/опциональные переменные окружения:
set JAM_SECRET=dev-secret-change-me        # секрет подписи JWT
set JAM_HTTP_PORT=8080                     # REST + WebSocket (по умолчанию 8080)
set JAM_MEDIA_PORT=9000                    # UDP медиа-релея (по умолчанию 9000)
set JAM_PUBLIC_URL=http://127.0.0.1:8080   # для OAuth redirect_uri

# OAuth (без них соответствующие кнопки вернут 501):
set GOOGLE_CLIENT_ID=... & set GOOGLE_CLIENT_SECRET=...
set YANDEX_CLIENT_ID=... & set YANDEX_CLIENT_SECRET=...
set VK_CLIENT_ID=...     & set VK_CLIENT_SECRET=...

cargo run --release -p jam-server
```

БД — SQLite-файл `jamspace.db` рядом с бинарником, создаётся автоматически.

## Запуск клиента

```bash
cargo run --release -p jam-client
```

1. Экран входа: логин/пароль (регистрация/вход) или OAuth — кнопка открывает браузер,
   после авторизации страница покажет JWT — скопируйте его в поле «Токен».
2. Создайте комнату или войдите в существующую.
3. В комнате: выберите входное устройство (микрофон / линейный вход звуковой карты /
   Stereo Mix), включите при необходимости локальный мониторинг, общайтесь в чате,
   запускайте семплер (WAV/MP3) и лупер, включайте камеру.

## Доступ к серверу из сети

Сервер слушает `0.0.0.0` — доступен всем устройствам сети. Чтобы брандмауэр Windows
пропускал подключения, один раз запустите `open_ports.bat` **от имени администратора**
(открывает TCP 8080 и UDP 9000). Клиенты в локальной сети указывают адрес сервера:
`http://192.168.31.245:8080`.

Для доступа через интернет дополнительно пробросьте на роутере TCP 8080 и UDP 9000
на этот компьютер и задайте `JAM_PUBLIC_URL` с внешним адресом (нужен для OAuth).

## Установщик Windows

Готовый установщик собирается встроенным в Windows IExpress:

```bat
iexpress /N /Q installer\fork_jam.sed
```

Результат — `installer\output\fork_jam_setup_0.1.0.exe`: распаковывает клиент и
(опционально) сервер в `%LOCALAPPDATA%\Programs\fork_jam`, создаёт ярлыки на рабочем
столе и в меню «Пуск». Права администратора не нужны. Тихая установка:
`fork_jam_setup_0.1.0.exe /Q`. Удаление — ярлык «Uninstall fork_jam» в меню «Пуск».
В `installer\fork_jam.iss` также лежит скрипт для Inno Setup (красивее мастер,
если Inno Setup доступен).

## Сборка клиента под macOS (Apple Silicon)

macOS-приложение собирается только на Mac — см. `packaging/macos/README.md`.
Команда `bash packaging/macos/build_dmg.sh` производит `JamSpace-macos-arm64.dmg`.

## Как достигается низкая задержка

- Аудио-кадр 5 мс (240 сэмплов @ 48 кГц), Opus application=Audio, complexity 5.
- UDP без повторных передач: потери закрывает PLC декодера, а не ретрансляция.
- Джиттер-буфер всего 3 кадра (15 мс) на участника.
- В RT-колбэке захвата нет аллокаций и блокировок (lock-free ringbuf).
- Видео — отдельным низкоприоритетным потоком (≤10 fps, 320×240, JPEG ≤1300 байт,
  без UDP-фрагментации), не влияет на аудио.
