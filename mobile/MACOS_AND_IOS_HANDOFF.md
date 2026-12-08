# DeskControl — macOS (`.dmg`) & iOS Viewer (`.ipa`) Build & Handoff Guide

เอกสารนี้เตรียมไว้สำหรับนำไปทำต่อบนเครื่อง **macOS (Xcode + Rust)** เพื่อสร้าง:
1. **macOS Desktop App (`.app` / `.dmg`)** จาก `crates/rdesk-app`
2. **iOS Native Viewer App (`.ipa` / TestFlight)** จาก `crates/rdesk-mobile-ffi` + `mobile/ios/` (ฝั่ง iOS เป็น **Viewer-only** สำหรับรีโมทไปคุม PC เท่านั้น ตามข้อจำกัด iOS)

---

## สภาพแวดล้อมที่ต้องมีบน macOS
- **Xcode** (พร้อม iOS SDK และ Command Line Tools: `xcode-select --install`)
- **Rust (`rustup`)**:
  ```bash
  # สำหรับ macOS Universal / Apple Silicon + Intel
  rustup target add aarch64-apple-darwin x86_64-apple-darwin

  # สำหรับ iOS Device + Simulator
  rustup target add aarch64-apple-ios aarch64-apple-ios-sim
  ```
- Optional สำหรับแพ็ก `.dmg` สวยๆ: `brew install create-dmg` (หรือใช้ `hdiutil` ที่มีใน macOS อยู่แล้ว)

---

## ส่วนที่ 1: ทำ macOS App (`.app` & `DeskControl.dmg`)

### สถานะปัจจุบันใน Codebase (`crates/rdesk-app`)
- Core UI (`egui`/`eframe`), Networking (`net.rs`), Crypto/TOTP (`rdesk-core`), Relay Account Sync (`audit.rs`), OpenH264 (`codec.rs`), File Transfer (`files.rs`), และ Clipboard (`clipboard.rs`) **เป็น cross-platform แล้ว**
- ส่วนที่ปัจจุบันมี `#[cfg(not(windows))]` stub อยู่ (หากต้องการให้ macOS เป็น **Host** ด้วย):
  - `crates/rdesk-app/src/capture.rs` (จับภาพหน้าจอ: ปัจจุบันใช้ DXGI บน Windows — บน macOS ให้เพิ่ม `CoreGraphics` `CGDisplayCreateImage` / `ScreenCaptureKit`)
  - `crates/rdesk-app/src/input.rs` (ฉีดเมาส์/คีย์บอร์ด: บน macOS ให้เพิ่ม `CGEventCreateMouseEvent` / `CGEventCreateKeyboardEvent` + ขอสิทธิ์ Accessibility)
  - `crates/rdesk-app/src/audio.rs` (เสียงระบบ: บน macOS ใช้ `ScreenCaptureKit` audio หรือ CoreAudio)
- หากต้องการทำ macOS เป็น **Viewer ก่อน** สามารถ build ได้ทันทีหลังแก้ `#[cfg(not(windows))]` (ถ้ามี warning/error เล็กน้อยตอน compile บน Darwin เช่น tray icon หรือ service check ให้ครอบ `#[cfg(windows)]` ให้เรียบร้อย)

### ขั้นตอน Build `.app` และ `.dmg` บน macOS
```bash
# 1. ทดสอบ workspace บน macOS
cargo test --workspace

# 2. Build Release Binary (Apple Silicon หรือ Universal)
cargo build --release -p rdesk-app --target aarch64-apple-darwin

# 3. สร้าง .app Bundle
APP_DIR="target/package/DeskControl.app"
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"
cp target/aarch64-apple-darwin/release/rdesk "$APP_DIR/Contents/MacOS/DeskControl"

cat > "$APP_DIR/Contents/Info.plist" << 'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>DeskControl</string>
  <key>CFBundleDisplayName</key><string>DeskControl</string>
  <key>CFBundleIdentifier</key><string>com.tardev.deskcontrol</string>
  <key>CFBundleVersion</key><string>0.1.0</string>
  <key>CFBundleShortVersionString</key><string>0.1.0</string>
  <key>CFBundleExecutable</key><string>DeskControl</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
EOF

# 4. (แนะนำ) Code Sign & Pack .dmg
codesign --force --deep --sign - "$APP_DIR"
hdiutil create -volname "DeskControl" -srcfolder "$APP_DIR" -ov -format UDZO "target/package/DeskControl-macos.dmg"
```
> **อัปโหลดขึ้น Relay**: นำ `DeskControl-macos.dmg` มาวางใน `target/package/` แล้วเพิ่มปุ่มดาวน์โหลดใน `pwa/download.html` (`/downloads/DeskControl-macos.dmg`) ได้ทันที

---

## ส่วนที่ 2: ทำ iOS Viewer App (`.ipa` / TestFlight)

### สิ่งที่มีให้แล้วใน Repo
1. **Rust C-FFI Core**: `crates/rdesk-mobile-ffi/`
   - Header: `crates/rdesk-mobile-ffi/include/rdesk_mobile.h` + `module.modulemap`
   - รองรับครบ: Noise_XX E2E, H.264 Annex-B frames (`on_video_frame`), PCM Audio ที่ถอด zstd แล้ว (`on_audio`), Chat (`on_chat` / `rdesk_mobile_send_chat`), TOTP 2FA (ส่งผ่าน `password|123456`), Privacy Blank / Block Input, Quick Command, OCR, Multi-Monitor
2. **Script สร้าง XCFramework**: `mobile/ios/build-ios-xcframework.sh`
3. **Swift Starter Bridges**:
   - `mobile/ios/DeskControlBridge.swift` (เชื่อมต่อ `RdeskMobileFFI`)
   - `mobile/ios/H264VideoView.swift` (`AVSampleBufferDisplayLayer` Hardware H.264 Decoder)

### ขั้นตอนสร้างโปรเจกต์ Xcode & Build บน macOS
1. **Build `RdeskMobileFFI.xcframework`**:
   ```bash
   cd mobile/ios
   chmod +x build-ios-xcframework.sh
   ./build-ios-xcframework.sh
   # ผลลัพธ์อยู่ที่: target/ios-xcframework/RdeskMobileFFI.xcframework
   ```
2. **สร้าง Xcode App Project (`DeskControl-iOS`)**:
   - File → New → Project → **iOS App** (SwiftUI, Bundle ID: `com.tardev.deskcontrol.ios`, Minimum Deployment: iOS 16.0)
   - ลาก `target/ios-xcframework/RdeskMobileFFI.xcframework` เข้า **Frameworks, Libraries, and Embedded Content** (Embed: *Do Not Embed* เพราะเป็น static library `.a`)
   - เพิ่ม system frameworks: `VideoToolbox`, `CoreMedia`, `AVFoundation`, `Security`
   - ใส่ไฟล์ `DeskControlBridge.swift` และ `H264VideoView.swift` เข้าโปรเจกต์
3. **ต่อยอด UI & ฟีเจอร์ใน SwiftUI (ให้เทียบเท่า Android/PWA)**:
   - **Home Screen**:
     - Relay default: `wss://rdesk-relay.riki-api.online/ws`
     - Remote ID, Password, Unattended toggle, **2FA Code (6 digits)** (รวมเป็น `password|totp` ส่งเข้า `rdesk_mobile_connect`)
     - **Account Login & Cloud Address Book**: เรียก REST API `/api/login`, `/api/register`, `/api/devices` ด้วย `URLSession` และเก็บ token ใน **iOS Keychain** (สามารถล็อกด้วย Face ID / Touch ID ได้)
   - **Session Screen (Viewer-Only)**:
     - Fullscreen `H264VideoView` + Gestures:
       - Drag 1 นิ้ว = Touchpad/Direct `rdesk_mobile_send_mouse_move`
       - Tap = Left Click, Long Press / 2-finger Tap = Right Click
       - Double-tap-hold / Drag toggle = Drag
       - 2-finger Drag = Scroll (`rdesk_mobile_send_mouse_wheel`), Pinch = Zoom
     - **Audio**: ต่อ `cbs.on_audio` เข้า `AVAudioEngine` + `AVAudioPlayerNode` (`48000 Hz`, 2 ch, Int16 -> Float32 PCM)
     - **Keyboard**: ใช้ hidden `UITextField` (รองรับ IME ภาษาไทย/อังกฤษ) ส่งเข้า `rdesk_mobile_send_unicode_text` + ปุ่มซ่อนคีย์บอร์ด
     - **Macro Bar & Tools**: `Ctrl+C`, `Ctrl+V`, `Alt+Tab`, `Win+D`, `TaskMgr`, `Audio`, `Blank Screen`, `Block Input`, `Switch Monitor`, `Quick Cmd`, `OCR Screen`, และ `Session Chat`

---

## Reference: Relay HTTP & WebSocket Endpoints (Server พร้อมใช้งานแล้ว)
- **WebSocket Relay**: `wss://rdesk-relay.riki-api.online/ws`
- **Account & Address Book REST API**:
  - `POST https://rdesk-relay.riki-api.online/api/register` `{ "username", "password" }`
  - `POST https://rdesk-relay.riki-api.online/api/login` `{ "username", "password" }`
  - `GET https://rdesk-relay.riki-api.online/api/devices` (`Authorization: Bearer <token>`)
  - `POST https://rdesk-relay.riki-api.online/api/devices` `{ "peer_id", "alias", "mac_address", "fingerprint" }`
  - `DELETE https://rdesk-relay.riki-api.online/api/devices?peer_id=<id>`
- **Downloads & Update Manifest**:
  - `https://rdesk-relay.riki-api.online/update.json`
  - `https://rdesk-relay.riki-api.online/download`
