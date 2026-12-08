import SwiftUI

struct HomeView: View {
    @EnvironmentObject var bridge: DeskControlBridge
    @EnvironmentObject var account: AccountService

    @AppStorage("lastRemoteId") private var remoteId = ""
    @AppStorage("clientName") private var clientName = UIDevice.current.name
    @State private var password = ""
    @State private var totp = ""
    @State private var unattended = false
    @State private var recents: [RecentPeer] = RecentStore.load()
    @State private var showSettings = false
    @State private var showLogin = false
    @State private var showSaveSheet = false
    @FocusState private var focused: Field?

    enum Field { case id, password, totp }

    private var digits: String { remoteId.filter(\.isNumber) }
    private var canConnect: Bool {
        digits.count == 9 && bridge.relayOnline && !isBusy
    }
    private var isBusy: Bool {
        switch bridge.phase {
        case .connecting, .waitingConsent: return true
        default: return false
        }
    }

    var body: some View {
        NavigationStack {
            List {
                Section {
                    relayStatus
                }

                Section("Connect to a PC") {
                    TextField("Remote ID (9 digits)", text: $remoteId)
                        .keyboardType(.numberPad)
                        .font(.system(.title3, design: .monospaced))
                        .focused($focused, equals: .id)
                        .onChange(of: remoteId) { v in
                            let f = String(v.filter(\.isNumber).prefix(9))
                            if f != v { remoteId = f }
                        }
                    SecureField(unattended ? "Permanent password" : "One-time password", text: $password)
                        .textContentType(.password)
                        .focused($focused, equals: .password)
                    Toggle("Unattended access", isOn: $unattended)
                    TextField("2FA code (if enabled on host)", text: $totp)
                        .keyboardType(.numberPad)
                        .textContentType(.oneTimeCode)
                        .focused($focused, equals: .totp)
                        .onChange(of: totp) { v in
                            let f = String(v.filter(\.isNumber).prefix(6))
                            if f != v { totp = f }
                        }
                    Button(action: connect) {
                        HStack {
                            Spacer()
                            if isBusy { ProgressView().padding(.trailing, 6) }
                            Text(isBusy ? "Connecting…" : "Connect").bold()
                            Spacer()
                        }
                    }
                    .disabled(!canConnect)
                }

                phaseSection

                if !recents.isEmpty {
                    Section("Recent") {
                        ForEach(recents) { r in
                            Button {
                                fill(id: r.id, unattended: r.unattended)
                            } label: {
                                peerRow(title: r.alias.isEmpty ? formatId(r.id) : r.alias,
                                        subtitle: r.alias.isEmpty ? (r.unattended ? "Unattended" : "Attended") : formatId(r.id),
                                        icon: "clock.arrow.circlepath")
                            }
                        }
                        .onDelete { idx in
                            idx.map { recents[$0].id }.forEach(RecentStore.remove)
                            recents = RecentStore.load()
                        }
                    }
                }

                addressBookSection
            }
            .navigationTitle("DeskControl")
            .toolbar {
                ToolbarItem(placement: .navigationBarTrailing) {
                    Button { showSettings = true } label: { Image(systemName: "gearshape") }
                }
                ToolbarItemGroup(placement: .keyboard) {
                    Spacer()
                    Button("Done") { focused = nil }
                }
            }
            .refreshable { await account.refresh() }
            .sheet(isPresented: $showSettings) { SettingsView() }
            .sheet(isPresented: $showLogin) { LoginView() }
            .sheet(isPresented: $showSaveSheet) { SaveDeviceView(peerId: digits) }
            .task {
                if account.locked { await account.unlock() } else { await account.refresh() }
            }
            .onChange(of: bridge.isConnected) { connected in
                if connected {
                    RecentStore.remember(id: digits, alias: bridge.hostName, unattended: unattended)
                    recents = RecentStore.load()
                    totp = ""
                    if !unattended { password = "" }
                }
            }
        }
    }

    private var relayStatus: some View {
        HStack(spacing: 10) {
            Circle()
                .fill(bridge.relayOnline ? Color.green : Color.orange)
                .frame(width: 10, height: 10)
            VStack(alignment: .leading, spacing: 2) {
                Text(bridge.relayOnline ? "Relay online" : "Relay offline").font(.subheadline.bold())
                Text(bridge.relayStatusText).font(.caption).foregroundStyle(.secondary).lineLimit(2)
            }
        }
    }

    @ViewBuilder private var phaseSection: some View {
        switch bridge.phase {
        case .connecting(let stage):
            Section { Label(stage, systemImage: "antenna.radiowaves.left.and.right") }
        case .waitingConsent(let sas, let fp):
            Section("Waiting for the host to accept") {
                VStack(alignment: .leading, spacing: 6) {
                    Text("Verify this code matches the host's screen:").font(.footnote)
                    Text(sas).font(.system(.largeTitle, design: .monospaced).bold())
                    Text(fp).font(.caption2.monospaced()).foregroundStyle(.secondary)
                }
                Button("Cancel", role: .destructive) { bridge.disconnect() }
            }
        case .disconnected(let reason):
            Section {
                Label(reason, systemImage: "exclamationmark.triangle").foregroundStyle(.orange)
            }
        default:
            EmptyView()
        }
    }

    @ViewBuilder private var addressBookSection: some View {
        Section {
            if account.locked {
                Button { Task { await account.unlock() } } label: {
                    Label("Unlock address book", systemImage: "faceid")
                }
            } else if account.isLoggedIn {
                ForEach(account.devices) { d in
                    Button { fill(id: d.peer_id, unattended: true) } label: {
                        peerRow(title: d.alias.isEmpty ? formatId(d.peer_id) : d.alias,
                                subtitle: formatId(d.peer_id), icon: "desktopcomputer")
                    }
                }
                .onDelete { idx in
                    let ids = idx.map { account.devices[$0].peer_id }
                    Task { for id in ids { await account.delete(peerId: id) } }
                }
                if digits.count == 9 && !account.devices.contains(where: { $0.peer_id == digits }) {
                    Button { showSaveSheet = true } label: {
                        Label("Save \(formatId(digits)) to address book", systemImage: "plus.circle")
                    }
                }
            } else {
                Button { showLogin = true } label: {
                    Label("Sign in to sync your address book", systemImage: "person.crop.circle.badge.plus")
                }
            }
            if let err = account.lastError {
                Text(err).font(.caption).foregroundStyle(.red)
            }
        } header: {
            HStack {
                Text("Address Book")
                Spacer()
                if let u = account.username, !account.locked { Text(u).textCase(nil) }
            }
        }
    }

    private func peerRow(title: String, subtitle: String, icon: String) -> some View {
        HStack(spacing: 12) {
            Image(systemName: icon).foregroundStyle(.tint).frame(width: 24)
            VStack(alignment: .leading) {
                Text(title).foregroundStyle(.primary)
                Text(subtitle).font(.caption.monospaced()).foregroundStyle(.secondary)
            }
        }
    }

    private func fill(id: String, unattended u: Bool) {
        remoteId = id.filter(\.isNumber)
        unattended = u
        focused = .password
    }

    private func connect() {
        focused = nil
        guard let id = UInt32(digits) else { return }
        bridge.connect(targetId: id, unattended: unattended, password: password, totp: totp,
                       clientName: clientName.isEmpty ? "DeskControl iOS" : clientName)
    }
}

func formatId(_ id: String) -> String {
    let d = Array(id.filter(\.isNumber))
    guard d.count == 9 else { return id }
    return "\(String(d[0..<3])) \(String(d[3..<6])) \(String(d[6..<9]))"
}

struct LoginView: View {
    @EnvironmentObject var account: AccountService
    @Environment(\.dismiss) private var dismiss
    @State private var username = ""
    @State private var password = ""
    @State private var register = false

    var body: some View {
        NavigationStack {
            Form {
                Picker("", selection: $register) {
                    Text("Sign in").tag(false)
                    Text("Create account").tag(true)
                }
                .pickerStyle(.segmented)
                Section {
                    TextField("Username", text: $username)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .textContentType(.username)
                    SecureField("Password", text: $password)
                        .textContentType(register ? .newPassword : .password)
                }
                if let e = account.lastError { Text(e).foregroundStyle(.red).font(.footnote) }
                Button {
                    Task {
                        await account.login(username: username, password: password, register: register)
                        if account.isLoggedIn { dismiss() }
                    }
                } label: {
                    HStack { Spacer(); if account.busy { ProgressView() } else { Text(register ? "Create account" : "Sign in").bold() }; Spacer() }
                }
                .disabled(username.isEmpty || password.isEmpty || account.busy)
            }
            .navigationTitle("DeskControl Account")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .cancellationAction) { Button("Close") { dismiss() } } }
        }
    }
}

struct SaveDeviceView: View {
    let peerId: String
    @EnvironmentObject var account: AccountService
    @EnvironmentObject var bridge: DeskControlBridge
    @Environment(\.dismiss) private var dismiss
    @State private var alias = ""

    var body: some View {
        NavigationStack {
            Form {
                LabeledContent("Remote ID", value: formatId(peerId))
                TextField("Name (e.g. Office PC)", text: $alias)
            }
            .navigationTitle("Save Device")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Save") {
                        Task {
                            await account.save(SavedDevice(peer_id: peerId, alias: alias,
                                                           fingerprint: bridge.fingerprint))
                            dismiss()
                        }
                    }
                }
            }
        }
        .presentationDetents([.medium])
    }
}

struct SettingsView: View {
    @EnvironmentObject var bridge: DeskControlBridge
    @EnvironmentObject var account: AccountService
    @Environment(\.dismiss) private var dismiss
    @AppStorage("relayUrl") private var relayUrl = defaultRelayUrl
    @AppStorage("clientName") private var clientName = UIDevice.current.name
    @AppStorage("pointerMode") private var pointerMode = PointerMode.touchpad.rawValue
    @State private var relayDraft = ""

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField("wss://…/ws", text: $relayDraft)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .keyboardType(.URL)
                    Button("Reset to default") { relayDraft = defaultRelayUrl }
                } header: {
                    Text("Rendezvous relay")
                } footer: {
                    Text("Sessions are end-to-end encrypted (Noise XX); the relay only forwards ciphertext.")
                }
                Section("This device") {
                    TextField("Name shown to the host", text: $clientName)
                    Picker("Default pointer", selection: $pointerMode) {
                        ForEach(PointerMode.allCases) { Text($0.rawValue).tag($0.rawValue) }
                    }
                }
                Section("Security") {
                    Toggle("Lock address book with Face ID / Touch ID", isOn: $account.biometricLock)
                    if account.isLoggedIn {
                        Button("Sign out \(account.username ?? "")", role: .destructive) { account.logout() }
                    }
                }
                Section("About") {
                    LabeledContent("Version", value: Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "-")
                    Link("Download DeskControl for PC / Mac",
                         destination: URL(string: "https://rdesk-relay.riki-api.online/download")!)
                }
            }
            .navigationTitle("Settings")
            .navigationBarTitleDisplayMode(.inline)
            .onAppear { relayDraft = relayUrl }
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") {
                        let r = relayDraft.trimmingCharacters(in: .whitespacesAndNewlines)
                        if !r.isEmpty, r != relayUrl {
                            relayUrl = r
                            bridge.setRelayUrl(r)
                            account.updateRelay(r)
                        }
                        dismiss()
                    }
                }
            }
        }
    }
}
