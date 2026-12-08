# DeskControl Native Mobile Plan (Android & iOS)

## Architecture: Shared Rust Core (`rdesk-mobile-ffi`) + Native UI

Instead of re-implementing Noise_XX, Ed25519, bincode framing, or relay networking in Kotlin/Swift, both native mobile apps will share a single UniFFI Rust library (`crates/rdesk-mobile-ffi`) built on `crates/rdesk-core`:

```
+-------------------------------------------------------------+
|                   DeskControl Mobile UI                     |
|   Android (Kotlin + Compose)   |   iOS (Swift + SwiftUI)    |
|   MediaCodec + SurfaceView     |   VideoToolbox + Metal     |
|   AudioTrack + Touchpad        |   AVAudioEngine + Touchpad |
+-------------------------------------------------------------+
                              |
                        UniFFI Bindings
                              v
+-------------------------------------------------------------+
|                 crates/rdesk-mobile-ffi (Rust)              |
|  - Tokio runtime + wss:// relay + direct TCP/UDP            |
|  - Noise_XX_25519_ChaChaPoly_BLAKE2s + PeerId + Auth        |
|  - Delivers raw H264AnnexB / AudioPacket / Chat / File      |
+-------------------------------------------------------------+
```

## Phase Breakdown

1. **Phase 1 — `crates/rdesk-mobile-ffi`**:
   - Define `uniffi` UDL / proc-macro interface: `DeskClient::connect(relay_url, target_id, mode, password)`, `send_input(...)`, `send_file(...)`, `send_chat(...)`, and callback trait `SessionListener` (`on_video_frame`, `on_audio`, `on_chat`, `on_auth_status`, `on_disconnected`).
   - Add `cargo-ndk` targets (`aarch64-linux-android`, `armv7-linux-androideabi`, `x86_64-linux-android`) and Apple targets (`aarch64-apple-ios`, `aarch64-apple-ios-sim`).
2. **Phase 2 — Android (`mobile/android`)**:
   - Jetpack Compose UI + `SurfaceView` backed by `android.media.MediaCodec` (`video/avc`).
   - `AudioTrack` PCM playback + Touchpad/Pinch-to-Zoom + Thai/EN IME bridge.
   - Optional Android Host Service using `MediaProjection` + `AccessibilityService`.
3. **Phase 3 — iOS (`mobile/ios`, requires macOS + Xcode)**:
   - SwiftUI + `AVSampleBufferDisplayLayer` / `VTDecompressionSession` hardware H.264 decode.
   - Face ID / Touch ID lock for saved Unattended peers + TestFlight distribution.
