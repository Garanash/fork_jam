#!/usr/bin/env bash
# Сборка установщика JamSpace для macOS (Apple Silicon, arm64).
# Запускать НА Mac:  bash packaging/macos/build_dmg.sh
# Результат: JamSpace-macos-arm64.dmg в корне проекта.
set -euo pipefail

cd "$(dirname "$0")/../.."
ROOT="$(pwd)"
TARGET=aarch64-apple-darwin
APP=JamSpace.app
DMG=JamSpace-macos-arm64.dmg

echo "==> Проверяю инструменты"
command -v cargo  >/dev/null || { echo "Нужен Rust: https://rustup.rs"; exit 1; }
command -v cmake  >/dev/null || { echo "Нужен cmake: brew install cmake"; exit 1; }
command -v hdiutil >/dev/null || { echo "hdiutil не найден (нужна macOS)"; exit 1; }

echo "==> Добавляю target $TARGET"
rustup target add "$TARGET"

echo "==> Собираю jam-client (release, arm64)"
cargo build --release --target "$TARGET" -p jam-client

echo "==> Собираю $APP"
rm -rf "$APP" "$DMG"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "target/$TARGET/release/jam-client" "$APP/Contents/MacOS/"
cp packaging/macos/Info.plist "$APP/Contents/"

echo "==> Ad-hoc подпись (достаточно для запуска на своём Mac)"
codesign --force --deep --sign - "$APP" 2>/dev/null || \
    echo "   codesign недоступен — пропускаю (при первом запуске: ПКМ → Открыть)"

echo "==> Создаю $DMG"
hdiutil create -volname JamSpace -srcfolder "$APP" -ov -format UDZO "$DMG"

echo ""
echo "Готово: $ROOT/$DMG"
echo "Установка: открыть DMG и перетащить JamSpace.app в Программы."
echo "Первый запуск: ПКМ по JamSpace.app → «Открыть» (Gatekeeper)."
echo ""
echo "Для распространения другим людям понадобится Apple Developer ID:"
echo "  codesign --force --deep --options runtime \\"
echo "      --entitlements packaging/macos/entitlements.plist \\"
echo "      --sign \"Developer ID Application: ВАШЕ ИМЯ\" $APP"
