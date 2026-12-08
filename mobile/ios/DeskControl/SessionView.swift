import SwiftUI

struct SessionView: View {
    @EnvironmentObject var bridge: DeskControlBridge
    @AppStorage("pointerMode") private var pointerModeRaw = PointerMode.touchpad.rawValue

    @State private var keyboardVisible = false
    @State private var showMacros = true
    @State private var toolbarExpanded = true
    @State private var audioOn = false
    @State private var blankOn = false
    @State private var blockOn = false
    @State private var resetToken = 0
    @State private var sheet: ToolSheet?
    @State private var confirmDisconnect = false
    @State private var audio = RemoteAudioPlayer()

    enum ToolSheet: String, Identifiable {
        case chat, command, ocr, help
        var id: String { rawValue }
    }

    private var mode: PointerMode { PointerMode(rawValue: pointerModeRaw) ?? .touchpad }

    var body: some View {
        ZStack(alignment: .top) {
            RemoteScreen(bridge: bridge, mode: mode, keyboardVisible: $keyboardVisible, resetToken: resetToken)
                .ignoresSafeArea()

            if bridge.frameSize == .zero {
                VStack(spacing: 12) {
                    ProgressView()
                    Text("Waiting for video from \(bridge.hostName.isEmpty ? "host" : bridge.hostName)…")
                        .font(.footnote).foregroundStyle(.secondary)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .allowsHitTesting(false)
            }

            VStack(spacing: 8) {
                topBar
                Spacer()
                if showMacros { MacroBar(bridge: bridge) }
            }
            .padding(.horizontal, 8)
            .padding(.bottom, 4)
        }
        .statusBarHidden(true)
        .persistentSystemOverlays(.hidden)
        .sheet(item: $sheet) { s in
            switch s {
            case .chat: ChatSheet()
            case .command: CommandSheet()
            case .ocr: OcrSheet()
            case .help: GestureHelpSheet()
            }
        }
        .confirmationDialog("Disconnect from \(bridge.hostName)?", isPresented: $confirmDisconnect, titleVisibility: .visible) {
            Button("Disconnect", role: .destructive) { bridge.disconnect() }
        }
        .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillHideNotification)) { _ in
            keyboardVisible = false
        }
        .onAppear {
            UIApplication.shared.isIdleTimerDisabled = true
            bridge.onAudio = { [audio] rate, ch, pcm in audio.enqueue(sampleRate: rate, channels: ch, pcm: pcm) }
        }
        .onDisappear {
            UIApplication.shared.isIdleTimerDisabled = false
            bridge.onAudio = nil
            audio.stop()
        }
    }

    private var topBar: some View {
        HStack(spacing: 4) {
            if toolbarExpanded {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 4) {
                        ToolButton(icon: "xmark.circle.fill", tint: .red) { confirmDisconnect = true }
                        ToolButton(icon: keyboardVisible ? "keyboard.chevron.compact.down" : "keyboard",
                                   active: keyboardVisible) { keyboardVisible.toggle() }
                        ToolButton(icon: mode == .touchpad ? "rectangle.and.hand.point.up.left" : "hand.point.up.left",
                                   label: mode.rawValue) {
                            pointerModeRaw = (mode == .touchpad ? PointerMode.direct : .touchpad).rawValue
                        }
                        ToolButton(icon: "command", active: showMacros) { showMacros.toggle() }
                        if bridge.monitors.count > 1 {
                            Menu {
                                ForEach(bridge.monitors) { m in
                                    Button {
                                        bridge.selectMonitor(m.index)
                                        resetToken += 1
                                    } label: {
                                        Label("\(m.name) (\(m.width)×\(m.height))",
                                              systemImage: m.index == bridge.activeMonitor ? "checkmark" : "display")
                                    }
                                }
                            } label: { ToolLabel(icon: "display.2", label: "\(bridge.activeMonitor + 1)") }
                        }
                        ToolButton(icon: audioOn ? "speaker.wave.2.fill" : "speaker.slash", active: audioOn) {
                            audioOn.toggle()
                            if audioOn { audio.start() } else { audio.stop() }
                            bridge.setAudio(audioOn)
                        }
                        ToolButton(icon: "bubble.left.and.bubble.right", badge: bridge.unreadChat) {
                            bridge.unreadChat = 0
                            sheet = .chat
                        }
                        Menu {
                            Toggle(isOn: Binding(get: { blankOn }, set: { blankOn = $0; bridge.setBlankScreen($0) })) {
                                Label("Blank host screen", systemImage: "eye.slash")
                            }
                            Toggle(isOn: Binding(get: { blockOn }, set: { blockOn = $0; bridge.setBlockInput($0) })) {
                                Label("Block host input", systemImage: "hand.raised")
                            }
                            Button { sheet = .command } label: { Label("Quick command", systemImage: "terminal") }
                            Button { sheet = .ocr; bridge.requestOcr() } label: { Label("OCR screen text", systemImage: "text.viewfinder") }
                            Button { bridge.requestKeyframe(); resetToken += 1 } label: { Label("Refresh & reset zoom", systemImage: "arrow.clockwise") }
                            Button { sheet = .help } label: { Label("Gestures", systemImage: "questionmark.circle") }
                        } label: { ToolLabel(icon: "ellipsis.circle") }
                    }
                }
            }
            ToolButton(icon: toolbarExpanded ? "chevron.up" : "chevron.down") {
                withAnimation(.easeInOut(duration: 0.15)) { toolbarExpanded.toggle() }
            }
        }
        .padding(4)
        .background(.ultraThinMaterial, in: Capsule())
        .frame(maxWidth: toolbarExpanded ? .infinity : nil, alignment: .trailing)
        .frame(maxWidth: .infinity, alignment: .trailing)
        .padding(.top, 4)
    }
}

struct ToolLabel: View {
    var icon: String
    var label: String? = nil
    var active = false
    var tint: Color = .white
    var badge = 0

    var body: some View {
        HStack(spacing: 3) {
            Image(systemName: icon)
            if let label { Text(label).font(.caption2.bold()) }
        }
        .foregroundStyle(active ? Color.accentColor : tint)
        .frame(minWidth: 36, minHeight: 36)
        .padding(.horizontal, label == nil ? 0 : 6)
        .overlay(alignment: .topTrailing) {
            if badge > 0 {
                Text("\(badge)").font(.system(size: 10).bold()).padding(3)
                    .background(Color.red, in: Circle()).offset(x: 4, y: -2)
            }
        }
        .contentShape(Rectangle())
    }
}

struct ToolButton: View {
    var icon: String
    var label: String? = nil
    var active = false
    var tint: Color = .white
    var badge = 0
    var action: () -> Void

    var body: some View {
        Button(action: action) {
            ToolLabel(icon: icon, label: label, active: active, tint: tint, badge: badge)
        }
        .buttonStyle(.plain)
    }
}

/// Quick shortcut keys (sent as Windows VK combos; a macOS host maps Ctrl→⌘).
struct MacroBar: View {
    let bridge: DeskControlBridge

    private struct Macro: Identifiable {
        let id = UUID()
        let title: String
        let keys: [UInt16]
    }

    private let macros: [Macro] = [
        Macro(title: "Esc", keys: [VK.esc]),
        Macro(title: "Tab", keys: [VK.tab]),
        Macro(title: "Ctrl+C", keys: [VK.ctrl, VK.letter("c")]),
        Macro(title: "Ctrl+V", keys: [VK.ctrl, VK.letter("v")]),
        Macro(title: "Ctrl+X", keys: [VK.ctrl, VK.letter("x")]),
        Macro(title: "Ctrl+Z", keys: [VK.ctrl, VK.letter("z")]),
        Macro(title: "Ctrl+A", keys: [VK.ctrl, VK.letter("a")]),
        Macro(title: "Alt+Tab", keys: [VK.alt, VK.tab]),
        Macro(title: "Win", keys: [VK.win]),
        Macro(title: "Win+D", keys: [VK.win, VK.letter("d")]),
        Macro(title: "Win+E", keys: [VK.win, VK.letter("e")]),
        Macro(title: "TaskMgr", keys: [VK.ctrl, VK.shift, VK.esc]),
        Macro(title: "Alt+F4", keys: [VK.alt, VK.f(4)]),
        Macro(title: "←", keys: [VK.left]),
        Macro(title: "↑", keys: [VK.up]),
        Macro(title: "↓", keys: [VK.down]),
        Macro(title: "→", keys: [VK.right]),
        Macro(title: "Home", keys: [VK.home]),
        Macro(title: "End", keys: [VK.end]),
        Macro(title: "PgUp", keys: [VK.pageUp]),
        Macro(title: "PgDn", keys: [VK.pageDown]),
        Macro(title: "Del", keys: [VK.delete]),
        Macro(title: "F5", keys: [VK.f(5)]),
        Macro(title: "F11", keys: [VK.f(11)]),
    ]

    var body: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 6) {
                ForEach(macros) { m in
                    Button(m.title) { bridge.sendCombo(m.keys) }
                        .font(.footnote.weight(.semibold))
                        .padding(.horizontal, 10)
                        .padding(.vertical, 7)
                        .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 8))
                        .buttonStyle(.plain)
                }
            }
            .padding(.horizontal, 2)
        }
    }
}

struct ChatSheet: View {
    @EnvironmentObject var bridge: DeskControlBridge
    @Environment(\.dismiss) private var dismiss
    @State private var draft = ""

    var body: some View {
        NavigationStack {
            VStack(spacing: 0) {
                ScrollViewReader { proxy in
                    ScrollView {
                        LazyVStack(alignment: .leading, spacing: 8) {
                            ForEach(bridge.chat) { line in
                                HStack {
                                    if line.isMine { Spacer(minLength: 40) }
                                    VStack(alignment: line.isMine ? .trailing : .leading, spacing: 2) {
                                        if !line.isMine { Text(line.sender).font(.caption2).foregroundStyle(.secondary) }
                                        Text(line.text)
                                            .padding(.horizontal, 12).padding(.vertical, 8)
                                            .background(line.isMine ? Color.accentColor : Color(.secondarySystemBackground),
                                                        in: RoundedRectangle(cornerRadius: 14))
                                    }
                                    if !line.isMine { Spacer(minLength: 40) }
                                }
                                .id(line.id)
                            }
                        }
                        .padding()
                    }
                    .onChange(of: bridge.chat.count) { _ in
                        if let last = bridge.chat.last { withAnimation { proxy.scrollTo(last.id, anchor: .bottom) } }
                    }
                }
                HStack {
                    TextField("Message", text: $draft, axis: .vertical)
                        .textFieldStyle(.roundedBorder)
                        .lineLimit(1...4)
                    Button {
                        bridge.sendChat(draft)
                        draft = ""
                    } label: { Image(systemName: "paperplane.fill") }
                    .disabled(draft.trimmingCharacters(in: .whitespaces).isEmpty)
                }
                .padding()
            }
            .navigationTitle("Chat with \(bridge.hostName)")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
            .onDisappear { bridge.unreadChat = 0 }
        }
    }
}

struct CommandSheet: View {
    @EnvironmentObject var bridge: DeskControlBridge
    @Environment(\.dismiss) private var dismiss
    @State private var command = ""

    private let presets = ["ipconfig", "systeminfo", "tasklist", "whoami", "hostname", "netstat -an"]

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField("Command", text: $command)
                        .font(.body.monospaced())
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .onSubmit { bridge.execCommand(command) }
                    Button("Run on host") { bridge.execCommand(command) }
                        .disabled(command.isEmpty)
                } footer: {
                    Text("Runs on the remote host (requires the host to allow Quick Command).")
                }
                Section("Presets") {
                    ScrollView(.horizontal, showsIndicators: false) {
                        HStack {
                            ForEach(presets, id: \.self) { p in
                                Button(p) { command = p; bridge.execCommand(p) }
                                    .buttonStyle(.bordered).font(.caption.monospaced())
                            }
                        }
                    }
                }
                if !bridge.commandOutput.isEmpty {
                    Section("Output") {
                        ScrollView(.horizontal) {
                            Text(bridge.commandOutput)
                                .font(.caption.monospaced())
                                .textSelection(.enabled)
                        }
                        Button("Copy output") { UIPasteboard.general.string = bridge.commandOutput }
                    }
                }
            }
            .navigationTitle("Quick Command")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
        }
    }
}

struct OcrSheet: View {
    @EnvironmentObject var bridge: DeskControlBridge
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            ScrollView {
                Text(bridge.ocrText.isEmpty ? "No text recognized." : bridge.ocrText)
                    .font(.callout)
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding()
            }
            .navigationTitle("Screen Text (OCR)")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Retry") { bridge.requestOcr() } }
                ToolbarItem(placement: .primaryAction) {
                    Button { UIPasteboard.general.string = bridge.ocrText } label: { Image(systemName: "doc.on.doc") }
                }
                ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } }
            }
        }
    }
}

struct GestureHelpSheet: View {
    @Environment(\.dismiss) private var dismiss
    private let rows: [(String, String)] = [
        ("hand.point.up.left", "1-finger drag — move pointer (Touchpad) / pointer follows finger (Direct)"),
        ("hand.tap", "Tap — left click · double-tap — double click"),
        ("hand.tap.fill", "2-finger tap or long press — right click"),
        ("arrow.up.and.down.and.arrow.left.and.right", "Tap, then hold & drag — drag with left button"),
        ("arrow.up.arrow.down", "2-finger drag — scroll"),
        ("plus.magnifyingglass", "Pinch — zoom (view follows the pointer)"),
        ("keyboard", "Keyboard button — type (Thai & English IME supported)"),
    ]

    var body: some View {
        NavigationStack {
            List(rows, id: \.1) { r in
                Label(r.1, systemImage: r.0)
            }
            .navigationTitle("Gestures")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
        }
        .presentationDetents([.medium, .large])
    }
}
