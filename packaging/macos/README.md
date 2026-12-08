# Установщик JamSpace для macOS (Apple Silicon)

Собрать macOS-приложение можно **только на Mac** (нужны macOS SDK и Xcode CLT —
кросс-сборка с Windows невозможна). Поэтому здесь готовый пакет: одна команда на Mac
производит `JamSpace-macos-arm64.dmg`.

## Шаги на Mac

1. Скопируйте весь проект на Mac (git clone / архив).
2. Установите зависимости:
   ```bash
   # Rust
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
   # cmake (нужен для сборки libopus) и Xcode Command Line Tools
   xcode-select --install
   brew install cmake
   ```
3. Соберите установщик:
   ```bash
   bash packaging/macos/build_dmg.sh
   ```
4. Готово: `JamSpace-macos-arm64.dmg` в корне проекта. Откройте его и перетащите
   `JamSpace.app` в «Программы».

## Первый запуск

- Приложение подписано ad-hoc, поэтому при первом запуске: **ПКМ по JamSpace.app →
  «Открыть»** → «Открыть» в диалоге Gatekeeper.
- macOS спросит доступ к **микрофону** и **камере** — разрешите (описания уже
  вшиты в Info.plist).
- В поле сервера укажите адрес машины с jam-server, например
  `http://192.168.31.245:8080`.

## Распространение другим людям

Ad-hoc подпись заставит каждого пользователя жать «Открыть» через ПКМ. Чтобы этого
избежать, нужен Apple Developer ID ($99/год): подпишите с Hardened Runtime
(entitlements.plist уже готов — в нём доступ к микрофону, камере и сети) и
пройдите нотаризацию через `xcrun notarytool`.
