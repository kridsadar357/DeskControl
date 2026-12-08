import Foundation
import Combine
import RdeskMobileFFI

final class DeskControlBridge: ObservableObject {
    @Published var relayOnline = false
    @Published var relayStatusText = "Connecting..."
    @Published var sessionState = "Idle"
    @Published var sasCode = ""
    @Published var isConnected = false

    private var handle: OpaquePointer?
    var onH264Frame: ((UInt32, UInt32, UInt32, Bool, UInt64, Data) -> Void)?

    init(relayUrl: String = "wss://rdesk-relay.riki-api.online/ws") {
        let selfPtr = Unmanaged.passUnretained(self).toOpaque()
        var cbs = RdeskMobileCallbacks()
        cbs.user_data = selfPtr
        cbs.on_relay_status = { ud, online, msgPtr in
            guard let ud else { return }
            let bridge = Unmanaged<DeskControlBridge>.fromOpaque(ud).takeUnretainedValue()
            let msg = msgPtr.map { String(cString: $0) } ?? ""
            DispatchQueue.main.async {
                bridge.relayOnline = online
                bridge.relayStatusText = msg
            }
        }
        cbs.on_session_event = { ud, jsonPtr in
            guard let ud, let jsonPtr else { return }
            let bridge = Unmanaged<DeskControlBridge>.fromOpaque(ud).takeUnretainedValue()
            let raw = String(cString: jsonPtr)
            DispatchQueue.main.async {
                bridge.sessionState = raw
                if raw.contains("\"Connected\"") {
                    bridge.isConnected = true
                } else if raw.contains("\"Disconnected\"") {
                    bridge.isConnected = false
                }
            }
        }
        cbs.on_video_frame = { ud, mon, w, h, kf, ts, dataPtr, len in
            guard let ud, let dataPtr else { return }
            let bridge = Unmanaged<DeskControlBridge>.fromOpaque(ud).takeUnretainedValue()
            let frameData = Data(bytes: dataPtr, count: len)
            bridge.onH264Frame?(mon, w, h, kf, ts, frameData)
        }
        self.handle = relayUrl.withCString { rdesk_mobile_create($0, cbs) }
    }

    func connect(targetId: UInt32, unattended: Bool, password: String) {
        guard let h = handle else { return }
        password.withCString { pwPtr in
            "DeskControl iOS".withCString { namePtr in
                rdesk_mobile_connect(h, targetId, unattended, pwPtr, namePtr)
            }
        }
    }

    func sendMouseMove(x: Float, y: Float, monitor: UInt32 = 0) {
        if let h = handle { rdesk_mobile_send_mouse_move(h, x, y, monitor) }
    }

    func sendMouseButton(button: UInt8, pressed: Bool, x: Float, y: Float, monitor: UInt32 = 0) {
        if let h = handle { rdesk_mobile_send_mouse_button(h, button, pressed, x, y, monitor) }
    }

    func sendUnicodeText(_ text: String) {
        guard let h = handle else { return }
        text.withCString { rdesk_mobile_send_unicode_text(h, $0) }
    }

    func disconnect() {
        if let h = handle { rdesk_mobile_disconnect(h) }
        isConnected = false
    }

    deinit {
        if let h = handle { rdesk_mobile_destroy(h) }
    }
}
