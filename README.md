# rdesk

`rdesk` is a fast, minimal, end-to-end encrypted remote desktop application written in Rust for Windows hosts/viewers with a lightweight Linux Docker rendezvous relay.

## Architecture

The Cargo workspace contains three crates:

1. **`crates/rdesk-core`**:
   - Versioned binary protocol (`PROTOCOL_VERSION = 1`), bounded `bincode` serialization, and 9-digit `PeerId` (`100 000 000`–`999 999 999`) derived deterministically from Ed25519 identity keys.
   - End-to-end encryption using **`Noise_XX_25519_ChaChaPoly_BLAKE2s`** (`snow`) with Ed25519-signed static X25519 identity proofs inside the Noise handshake, chunked AEAD framing for large frames, human-verifiable peer fingerprints + session SAS codes, Argon2id password hashing, and per-peer exponential-backoff rate limiting.
2. **`crates/rdesk-app`** (`rdesk.exe`):
   - Single Windows desktop binary acting as both **Host** and **Viewer** using `egui` / `eframe`.
   - **Networking**: races **Direct LAN TCP** and **UDP hole-punching** (`RDUP` sequenced reliable ARQ) before seamlessly falling back to the **WebSocket (`ws://` / `wss://`) relay**.
   - **Capture & Codecs**: Windows **DXGI Desktop Duplication** (with GDI `BitBlt` fallback), **Media Foundation Hardware H.264** encoder (`MFT_ENUM_FLAG_HARDWARE` for NVENC / AMF / QSV) falling back to **OpenH264** software H.264, multi-monitor switching, and adaptive bitrate/FPS control.
   - **Input**: Windows `SendInput` mouse (multi-monitor `MOUSEEVENTF_VIRTUALDESK` coordinates) and keyboard injection with **Thai & English layout mapping** (`KEYEVENTF_UNICODE` UTF-16 for typed characters + virtual keys/scancodes for shortcuts, `Win` key, and `SendSAS` `Ctrl+Alt+Del`).
   - **Collaboration**: bidirectional text & PNG image clipboard sync (with SHA-256 loop prevention), drag-and-drop + two-pane **resumable** file manager (`.rdeskpart` + SHA-256 verification), in-session chat (host & viewer), and optional WASAPI loopback **audio streaming**.
   - **Security & Controls**: visible Accept/Deny modal for every attended connection, persistent active-session banner with one-click **"Disconnect Everyone"**, View-Only mode, Block Remote User Input, Blank Screen (`WDA_EXCLUDEFROMCAPTURE` + `SC_MONITORPOWER`), Lock PC, Reboot & Reconnect, and optional **Windows Service** (`--service` / `--install-service`) for pre-login unattended access.
3. **`crates/rdesk-relay`**:
   - Lightweight in-memory WebSocket rendezvous and ciphertext relay (`0.0.0.0:7480`, `/healthz`). Never sees unencrypted frames, input, passwords, or session contents.

## Building on Windows

Prerequisites: Rust (`stable-x86_64-pc-windows-msvc`) and Visual Studio 2022 Build Tools (Desktop C++ + Windows 10/11 SDK).

```powershell
# Build release binaries (target\release\rdesk.exe and target\release\rdesk-relay.exe)
cargo build --release

# Run protocol, crypto, relay, capture, codec, input, clipboard, and file-transfer tests
cargo test --workspace
```

## Running Host & Viewer

1. Launch `target\release\rdesk.exe` on both machines.
2. Open **Settings** if you want to point **Rendezvous Relay WebSocket URL** at your relay (e.g. `wss://rdesk-relay.riki-api.online/ws` or `ws://127.0.0.1:7480/ws` for local testing).
3. On the **Viewer**, enter the Host's 9-digit **Remote ID** and **One-Time Password** (or check **Unattended** and enter the Host's permanent password), then click **Connect**.
4. On the **Host** (attended mode), review the Peer ID, Fingerprint, SAS code, and requested permissions in the popup and click **Accept** or **Deny**. While connected, a persistent red bar at the top offers a one-click **Disconnect Everyone** button.
5. In the **Viewer** window, move the mouse to the top edge to reveal the auto-hiding toolbar (Quality indicator, Monitor switcher, View-Only, Win/Win+, Ctrl+Alt+Del, Files, Audio, Actions, Chat, Pin, Disconnect).

### Unattended Windows Service

1. In **Settings**, enable **Enable unattended access with permanent password** and set a permanent password (stored as an Argon2id hash), then click **Save Settings**.
2. Click **Install / Sync Service (Admin)** (or run from an elevated Administrator PowerShell):

```powershell
.\target\release\rdesk.exe --install-service
```

This installs the `rdesk` Windows Service (`LocalSystem`, auto-start), copies your `identity.json` and `config.json` to `C:\ProgramData\rdesk`, enables `SoftwareSASGeneration` for `Ctrl+Alt+Del`, and supervises `--host-agent` inside the active console session—allowing connections at the Windows login screen and automatic reconnection after reboot.

To uninstall:

```powershell
.\target\release\rdesk.exe --uninstall-service
```

## Deploying the Relay

See [`deploy/README.md`](deploy/README.md) for the multi-stage Docker build, `compose.yaml` configuration (`127.0.0.1:7480`, `128m` memory limit), and Cloudflare Tunnel instructions.
