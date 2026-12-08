#!/usr/bin/env bash
# Builds DeskControl.app and DeskControl-macos.dmg for the current Mac architecture.
#
#   ./deploy/macos/build-macos-dmg.sh            # native arch (fast, smallest build tree)
#   UNIVERSAL=1 ./deploy/macos/build-macos-dmg.sh # arm64 + x86_64 universal binary
#   SIGN_ID="Developer ID Application: ..." ./deploy/macos/build-macos-dmg.sh
#
# Output: target/package/DeskControl.app, target/package/DeskControl-macos.dmg
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"

VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
PKG="target/package"
APP="$PKG/DeskControl.app"
# Signing identity: $SIGN_ID, else the local self-signed identity from
# create-local-signing-cert.sh (keeps macOS privacy permissions across rebuilds), else ad-hoc.
if [[ -z "${SIGN_ID:-}" ]]; then
  if security find-certificate -c "DeskControl Local Signing" >/dev/null 2>&1; then
    SIGN_ID="DeskControl Local Signing"
  else
    SIGN_ID="-"
    echo "note: ad-hoc signing; run deploy/macos/create-local-signing-cert.sh so Screen Recording /"
    echo "      Accessibility permissions survive rebuilds."
  fi
fi

if [[ "${UNIVERSAL:-0}" == "1" ]]; then
  rustup target add aarch64-apple-darwin x86_64-apple-darwin >/dev/null
  cargo build --release -p rdesk-app --target aarch64-apple-darwin
  cargo build --release -p rdesk-app --target x86_64-apple-darwin
  mkdir -p "$PKG"
  lipo -create -output "$PKG/rdesk-universal" \
    target/aarch64-apple-darwin/release/rdesk target/x86_64-apple-darwin/release/rdesk
  BIN="$PKG/rdesk-universal"
else
  cargo build --release -p rdesk-app
  BIN="target/release/rdesk"
fi

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/DeskControl"
strip -x "$APP/Contents/MacOS/DeskControl" 2>/dev/null || true

# App icon from assets/deskcontrol-logo.png (256px source, upscaled for the large slots).
ICONSET="$(mktemp -d)/DeskControl.iconset"
mkdir -p "$ICONSET"
for s in 16 32 128 256 512; do
  sips -z $s $s assets/deskcontrol-logo.png --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
  d=$((s * 2))
  sips -z $d $d assets/deskcontrol-logo.png --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/DeskControl.icns"
rm -rf "$(dirname "$ICONSET")"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>DeskControl</string>
  <key>CFBundleDisplayName</key><string>DeskControl</string>
  <key>CFBundleIdentifier</key><string>com.tardev.deskcontrol</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleExecutable</key><string>DeskControl</string>
  <key>CFBundleIconFile</key><string>DeskControl</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSAppleEventsUsageDescription</key><string>DeskControl uses System Events to restart this Mac when a remote operator requests Reboot &amp; Reconnect.</string>
  <key>NSScreenCaptureUsageDescription</key><string>DeskControl shares this screen with the remote viewer you approve.</string>
</dict>
</plist>
PLIST

codesign --force --deep --options runtime --sign "$SIGN_ID" "$APP"
echo "Signed with: $SIGN_ID"

DMG="$PKG/DeskControl-macos.dmg"
STAGE="$(mktemp -d)"
cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Applications"
rm -f "$DMG"
hdiutil create -volname "DeskControl" -srcfolder "$STAGE" -ov -format UDZO "$DMG" >/dev/null
rm -rf "$STAGE"
[[ "$SIGN_ID" != "-" ]] && codesign --sign "$SIGN_ID" "$DMG"

# macOS update manifest (served at /update-macos.json; Windows uses update.json).
DOWNLOAD_BASE="${DOWNLOAD_BASE:-https://rdesk-relay.riki-api.online/downloads}"
cat > "$PKG/update-macos.json" <<JSON
{
  "version": "${VERSION}",
  "notes": "DeskControl v${VERSION} for macOS",
  "download_url": "${DOWNLOAD_BASE}/DeskControl-macos.dmg"
}
JSON

echo "Built $APP"
echo "Built $DMG ($(du -h "$DMG" | cut -f1))"
echo "Built $PKG/update-macos.json"
