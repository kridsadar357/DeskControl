# DeskControl iOS Viewer

SwiftUI viewer app on top of the shared Rust core (`crates/rdesk-mobile-ffi`).

## Build & run

```bash
# 1. Build the Rust core (device + simulator). IOS_SIM=0 builds the device slice only.
./mobile/ios/build-ios-xcframework.sh

# 2. Open in Xcode, pick your Team under Signing & Capabilities, then Run.
open mobile/ios/DeskControl.xcodeproj
```

The Xcode build has a "Build Rust XCFramework" phase that runs step 1 automatically **only if**
the XCFramework is missing. After changing Rust code, re-run the script yourself.

## Archive an `.ipa` / TestFlight

```bash
cd mobile/ios
xcodebuild -project DeskControl.xcodeproj -scheme DeskControl -configuration Release \
  -destination 'generic/platform=iOS' -archivePath build/DeskControl.xcarchive \
  DEVELOPMENT_TEAM=<YOUR_TEAM_ID> archive
# Then Xcode → Window → Organizer → Distribute App (TestFlight / Ad Hoc),
# or: xcodebuild -exportArchive -archivePath build/DeskControl.xcarchive \
#       -exportOptionsPlist ExportOptions.plist -exportPath build/ipa
```

## Source map

| File | Purpose |
|---|---|
| `DeskControlBridge.swift` | Swift wrapper over the C FFI: relay status, session events, input, chat, audio, tools |
| `H264VideoView.swift` | Annex-B → AVCC, `AVSampleBufferDisplayLayer` hardware decode, keyframe recovery |
| `RemoteScreenView.swift` | Gestures (touchpad/direct, click, right-click, drag, scroll, pinch-zoom) + hidden keyboard field (Thai IME) |
| `SessionView.swift` | Session toolbar, macro bar, chat, quick command, OCR, gesture help |
| `HomeView.swift` | Connect form (ID / password / unattended / 2FA), recents, address book, login, settings |
| `AccountService.swift` | `/api/login`, `/api/register`, `/api/devices` + Keychain token + Face ID lock |
| `AudioPlayer.swift` | Int16 PCM → `AVAudioEngine` playback |

Keys are sent as Windows virtual-key codes; a macOS host maps Ctrl→⌘ and Win→Control.
