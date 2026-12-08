import SwiftUI

let defaultRelayUrl = "wss://rdesk-relay.riki-api.online/ws"

@main
struct DeskControlApp: App {
    @StateObject private var bridge: DeskControlBridge
    @StateObject private var account: AccountService

    init() {
        let relay = UserDefaults.standard.string(forKey: "relayUrl") ?? defaultRelayUrl
        _bridge = StateObject(wrappedValue: DeskControlBridge(relayUrl: relay))
        _account = StateObject(wrappedValue: AccountService(relayUrl: relay))
    }

    var body: some Scene {
        WindowGroup {
            RootView()
                .environmentObject(bridge)
                .environmentObject(account)
                .preferredColorScheme(.dark)
        }
    }
}

struct RootView: View {
    @EnvironmentObject var bridge: DeskControlBridge

    var body: some View {
        ZStack {
            HomeView()
            if bridge.isConnected {
                SessionView()
                    .transition(.opacity)
                    .zIndex(1)
            }
        }
        .animation(.easeInOut(duration: 0.2), value: bridge.isConnected)
    }
}

/// Recently used remote IDs (local only).
struct RecentPeer: Codable, Identifiable, Hashable {
    var id: String
    var alias: String
    var unattended: Bool
    var lastUsed: Date
}

enum RecentStore {
    private static let key = "recentPeers"

    static func load() -> [RecentPeer] {
        guard let d = UserDefaults.standard.data(forKey: key),
              let list = try? JSONDecoder().decode([RecentPeer].self, from: d) else { return [] }
        return list.sorted { $0.lastUsed > $1.lastUsed }
    }

    static func remember(id: String, alias: String, unattended: Bool) {
        var list = load().filter { $0.id != id }
        list.insert(RecentPeer(id: id, alias: alias, unattended: unattended, lastUsed: Date()), at: 0)
        if let d = try? JSONEncoder().encode(Array(list.prefix(12))) {
            UserDefaults.standard.set(d, forKey: key)
        }
    }

    static func remove(id: String) {
        let list = load().filter { $0.id != id }
        if let d = try? JSONEncoder().encode(list) { UserDefaults.standard.set(d, forKey: key) }
    }
}
