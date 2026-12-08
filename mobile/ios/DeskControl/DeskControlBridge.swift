import Foundation
import Combine
import RdeskMobileFFI

struct RemoteMonitor: Codable, Identifiable, Hashable {
    let index: UInt32
    let name: String
    let x: Int32
    let y: Int32
    let width: UInt32
    let height: UInt32
    let is_primary: Bool
    var id: UInt32 { index }
}

struct ChatLine: Identifiable, Hashable {
    let id = UUID()
    let sender: String
    let text: String
    let timestampMs: UInt64
    let isMine: Bool
}

enum SessionPhase: Equatable {
    case idle
    case connecting(stage: String)
    case waitingConsent(sas: String, fingerprint: String)
    case connected
    case disconnected(reason: String)
}

/// Swift wrapper around the Rust `rdesk-mobile-ffi` engine (Noise_XX E2E, relay, H.264, audio, chat).
/// All `@Published` state is mutated on the main thread.
final class DeskControlBridge: ObservableObject {
    @Published var relayOnline = false
    @Published var relayStatusText = "Connecting to relay…"
    @Published var phase: SessionPhase = .idle
    @Published var hostName = ""
    @Published var hostOS = ""
    @Published var sasCode = ""
    @Published var fingerprint = ""
    @Published var monitors: [RemoteMonitor] = []
    @Published var activeMonitor: UInt32 = 0
    @Published var chat: [ChatLine] = []
    @Published var unreadChat = 0
    @Published var commandOutput = ""
    @Published var ocrText = ""
    @Published var frameSize: CGSize = .zero

    var isConnected: Bool { phase == .connected }

    /// Called on a background thread for every H.264 Annex-B access unit.
    var onH264Frame: ((_ monitor: UInt32, _ width: UInt32, _ height: UInt32, _ keyframe: Bool, _ tsMs: UInt64, _ data: Data) -> Void)?
    /// Called on a background thread with interleaved Int16 PCM.
    var onAudio: ((_ sampleRate: UInt32, _ channels: UInt16, _ pcm: Data) -> Void)?

    private var handle: OpaquePointer?
    private(set) var relayUrl: String
    private var nextReqId: UInt64 = 1
    private var lastFrameSize: (UInt32, UInt32) = (0, 0)

    init(relayUrl: String) {
        self.relayUrl = relayUrl
        createEngine()
    }

    deinit {
        if let h = handle { rdesk_mobile_destroy(h) }
    }

    // MARK: Engine lifecycle

    private func createEngine() {
        let selfPtr = Unmanaged.passUnretained(self).toOpaque()
        var cbs = RdeskMobileCallbacks()
        cbs.user_data = selfPtr
        cbs.on_relay_status = { ud, online, msgPtr in
            guard let ud else { return }
            let bridge = Unmanaged<DeskControlBridge>.fromOpaque(ud).takeUnretainedValue()
            let msg = msgPtr.map { String(cString: $0) } ?? ""
            DispatchQueue.main.async {
                bridge.relayOnline = online
                bridge.relayStatusText = msg.isEmpty ? (online ? "Online" : "Offline") : msg
            }
        }
        cbs.on_session_event = { ud, jsonPtr in
            guard let ud, let jsonPtr else { return }
            let bridge = Unmanaged<DeskControlBridge>.fromOpaque(ud).takeUnretainedValue()
            let data = Data(String(cString: jsonPtr).utf8)
            DispatchQueue.main.async { bridge.handleSessionEvent(data) }
        }
        cbs.on_video_frame = { ud, mon, w, h, kf, ts, dataPtr, len in
            guard let ud, let dataPtr, len > 0 else { return }
            let bridge = Unmanaged<DeskControlBridge>.fromOpaque(ud).takeUnretainedValue()
            if bridge.lastFrameSize != (w, h) {
                bridge.lastFrameSize = (w, h)
                DispatchQueue.main.async { bridge.frameSize = CGSize(width: Int(w), height: Int(h)) }
            }
            bridge.onH264Frame?(mon, w, h, kf, ts, Data(bytes: dataPtr, count: len))
        }
        cbs.on_chat = { ud, senderPtr, textPtr, ts in
            guard let ud else { return }
            let bridge = Unmanaged<DeskControlBridge>.fromOpaque(ud).takeUnretainedValue()
            let sender = senderPtr.map { String(cString: $0) } ?? "Host"
            let text = textPtr.map { String(cString: $0) } ?? ""
            DispatchQueue.main.async {
                bridge.chat.append(ChatLine(sender: sender, text: text, timestampMs: ts, isMine: false))
                bridge.unreadChat += 1
            }
        }
        cbs.on_audio = { ud, rate, channels, _, pcmPtr, len in
            guard let ud, let pcmPtr, len > 0 else { return }
            let bridge = Unmanaged<DeskControlBridge>.fromOpaque(ud).takeUnretainedValue()
            bridge.onAudio?(rate, channels, Data(bytes: pcmPtr, count: len))
        }
        handle = relayUrl.withCString { rdesk_mobile_create($0, cbs) }
    }

    /// Restarts the engine against a different relay URL.
    func setRelayUrl(_ url: String) {
        let trimmed = url.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, trimmed != relayUrl else { return }
        if let h = handle { rdesk_mobile_destroy(h) }
        handle = nil
        relayUrl = trimmed
        relayOnline = false
        relayStatusText = "Connecting to relay…"
        createEngine()
    }

    private func handleSessionEvent(_ data: Data) {
        guard let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let type = obj["type"] as? String else { return }
        switch type {
        case "Connecting":
            phase = .connecting(stage: obj["stage"] as? String ?? "Connecting…")
        case "WaitingConsent":
            sasCode = obj["sas"] as? String ?? ""
            fingerprint = obj["fingerprint"] as? String ?? ""
            phase = .waitingConsent(sas: sasCode, fingerprint: fingerprint)
        case "Connected":
            hostName = obj["host_name"] as? String ?? ""
            hostOS = obj["host_os"] as? String ?? ""
            sasCode = obj["sas"] as? String ?? ""
            fingerprint = obj["fingerprint"] as? String ?? ""
            if let mons = obj["monitors"],
               let raw = try? JSONSerialization.data(withJSONObject: mons),
               let decoded = try? JSONDecoder().decode([RemoteMonitor].self, from: raw) {
                monitors = decoded
            }
            activeMonitor = monitors.first(where: { $0.is_primary })?.index ?? 0
            chat.removeAll()
            unreadChat = 0
            phase = .connected
        case "Disconnected":
            phase = .disconnected(reason: obj["reason"] as? String ?? "Disconnected")
            lastFrameSize = (0, 0)
            frameSize = .zero
        case "ExecCommandOutput":
            var out = ""
            if let e = obj["error"] as? String, !e.isEmpty { out += "Error: \(e)\n" }
            if let s = obj["stdout"] as? String, !s.isEmpty { out += s }
            if let s = obj["stderr"] as? String, !s.isEmpty { out += "\n[stderr]\n\(s)" }
            out += "\n[exit \(obj["exit_code"] as? Int ?? 0)]"
            commandOutput = out
        case "OcrResult":
            if let e = obj["error"] as? String, !e.isEmpty {
                ocrText = "Error: \(e)"
            } else {
                ocrText = obj["text"] as? String ?? ""
            }
        default:
            break
        }
    }

    // MARK: Session

    /// `totp` is optional; when present it is sent as `password|123456` (host-side 2FA).
    func connect(targetId: UInt32, unattended: Bool, password: String, totp: String, clientName: String) {
        guard let h = handle else { return }
        let code = totp.filter(\.isNumber)
        let secret = code.isEmpty ? password : "\(password)|\(code)"
        phase = .connecting(stage: "Requesting session…")
        secret.withCString { pwPtr in
            clientName.withCString { namePtr in
                rdesk_mobile_connect(h, targetId, unattended, pwPtr, namePtr)
            }
        }
    }

    func disconnect() {
        if let h = handle { rdesk_mobile_disconnect(h) }
        phase = .idle
    }

    // MARK: Input

    func sendMouseMove(x: Float, y: Float) {
        if let h = handle { rdesk_mobile_send_mouse_move(h, x, y, activeMonitor) }
    }

    /// button: 0 = left, 1 = right, 2 = middle
    func sendMouseButton(_ button: UInt8, pressed: Bool, x: Float, y: Float) {
        if let h = handle { rdesk_mobile_send_mouse_button(h, button, pressed, x, y, activeMonitor) }
    }

    func click(_ button: UInt8, x: Float, y: Float) {
        sendMouseButton(button, pressed: true, x: x, y: y)
        sendMouseButton(button, pressed: false, x: x, y: y)
    }

    /// Windows-style wheel deltas (120 per notch, positive = up / right).
    func sendWheel(dx: Int32, dy: Int32) {
        if let h = handle { rdesk_mobile_send_mouse_wheel(h, dx, dy) }
    }

    func sendKey(_ vk: UInt16, pressed: Bool, extended: Bool = false) {
        if let h = handle { rdesk_mobile_send_key(h, vk, 0, extended, pressed) }
    }

    /// Presses the keys in order, then releases them in reverse (e.g. [Ctrl, Shift, Esc]).
    func sendCombo(_ vks: [UInt16]) {
        for vk in vks { sendKey(vk, pressed: true, extended: VK.isExtended(vk)) }
        for vk in vks.reversed() { sendKey(vk, pressed: false, extended: VK.isExtended(vk)) }
    }

    func sendText(_ text: String) {
        guard let h = handle, !text.isEmpty else { return }
        text.withCString { rdesk_mobile_send_unicode_text(h, $0) }
    }

    // MARK: Tools

    func sendChat(_ text: String) {
        let t = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let h = handle, !t.isEmpty else { return }
        t.withCString { rdesk_mobile_send_chat(h, $0) }
        chat.append(ChatLine(sender: "Me", text: t, timestampMs: UInt64(Date().timeIntervalSince1970 * 1000), isMine: true))
    }

    func selectMonitor(_ index: UInt32) {
        guard let h = handle else { return }
        activeMonitor = index
        rdesk_mobile_select_monitor(h, index)
        rdesk_mobile_request_keyframe(h)
    }

    func requestKeyframe() {
        if let h = handle { rdesk_mobile_request_keyframe(h) }
    }

    func setAudio(_ on: Bool) { if let h = handle { rdesk_mobile_set_audio(h, on) } }
    func setBlankScreen(_ on: Bool) { if let h = handle { rdesk_mobile_set_blank_screen(h, on) } }
    func setBlockInput(_ on: Bool) { if let h = handle { rdesk_mobile_set_block_input(h, on) } }

    func execCommand(_ command: String) {
        guard let h = handle, !command.isEmpty else { return }
        commandOutput = "Running…"
        let id = nextReqId; nextReqId += 1
        command.withCString { rdesk_mobile_exec_command(h, id, $0) }
    }

    func requestOcr() {
        guard let h = handle else { return }
        ocrText = "Reading screen…"
        let id = nextReqId; nextReqId += 1
        rdesk_mobile_ocr_request(h, id, activeMonitor)
    }
}

/// Windows virtual-key codes understood by every DeskControl host.
enum VK {
    static let back: UInt16 = 0x08, tab: UInt16 = 0x09, enter: UInt16 = 0x0D
    static let shift: UInt16 = 0x10, ctrl: UInt16 = 0x11, alt: UInt16 = 0x12
    static let esc: UInt16 = 0x1B, space: UInt16 = 0x20
    static let pageUp: UInt16 = 0x21, pageDown: UInt16 = 0x22, end: UInt16 = 0x23, home: UInt16 = 0x24
    static let left: UInt16 = 0x25, up: UInt16 = 0x26, right: UInt16 = 0x27, down: UInt16 = 0x28
    static let delete: UInt16 = 0x2E, win: UInt16 = 0x5B
    static func letter(_ c: Character) -> UInt16 { UInt16(c.uppercased().unicodeScalars.first!.value) }
    static func f(_ n: Int) -> UInt16 { UInt16(0x70 + n - 1) }
    static func isExtended(_ vk: UInt16) -> Bool {
        switch vk {
        case 0x21...0x28, 0x2D, 0x2E, 0x5B, 0x5C: return true
        default: return false
        }
    }
}
