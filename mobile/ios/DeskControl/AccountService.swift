import Foundation
import Security
import LocalAuthentication

struct SavedDevice: Codable, Identifiable, Hashable {
    var peer_id: String
    var alias: String
    var mac_address: String
    var fingerprint: String
    var updated_at: UInt64?
    var id: String { peer_id }

    init(peer_id: String, alias: String, mac_address: String = "", fingerprint: String = "", updated_at: UInt64? = nil) {
        self.peer_id = peer_id
        self.alias = alias
        self.mac_address = mac_address
        self.fingerprint = fingerprint
        self.updated_at = updated_at
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        peer_id = try c.decode(String.self, forKey: .peer_id)
        alias = try c.decodeIfPresent(String.self, forKey: .alias) ?? ""
        mac_address = try c.decodeIfPresent(String.self, forKey: .mac_address) ?? ""
        fingerprint = try c.decodeIfPresent(String.self, forKey: .fingerprint) ?? ""
        updated_at = try c.decodeIfPresent(UInt64.self, forKey: .updated_at)
    }
}

/// Minimal Keychain wrapper for the account session token.
enum Keychain {
    private static let service = "com.tardev.deskcontrol.ios"

    static func set(_ value: String, for key: String) {
        let base: [String: Any] = [kSecClass as String: kSecClassGenericPassword,
                                   kSecAttrService as String: service,
                                   kSecAttrAccount as String: key]
        SecItemDelete(base as CFDictionary)
        var add = base
        add[kSecValueData as String] = Data(value.utf8)
        add[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        SecItemAdd(add as CFDictionary, nil)
    }

    static func get(_ key: String) -> String? {
        let q: [String: Any] = [kSecClass as String: kSecClassGenericPassword,
                                kSecAttrService as String: service,
                                kSecAttrAccount as String: key,
                                kSecReturnData as String: true,
                                kSecMatchLimit as String: kSecMatchLimitOne]
        var out: CFTypeRef?
        guard SecItemCopyMatching(q as CFDictionary, &out) == errSecSuccess, let d = out as? Data else { return nil }
        return String(data: d, encoding: .utf8)
    }

    static func delete(_ key: String) {
        let q: [String: Any] = [kSecClass as String: kSecClassGenericPassword,
                                kSecAttrService as String: service,
                                kSecAttrAccount as String: key]
        SecItemDelete(q as CFDictionary)
    }
}

/// Account login + cloud address book against the relay's REST API.
@MainActor
final class AccountService: ObservableObject {
    @Published private(set) var username: String?
    @Published private(set) var devices: [SavedDevice] = []
    @Published var lastError: String?
    @Published var busy = false
    @Published var locked = false

    @Published var biometricLock: Bool {
        didSet { UserDefaults.standard.set(biometricLock, forKey: "biometricLock") }
    }

    private var token: String?
    var apiBase: URL

    init(relayUrl: String) {
        apiBase = AccountService.apiBase(fromRelay: relayUrl)
        biometricLock = UserDefaults.standard.bool(forKey: "biometricLock")
        token = Keychain.get("token")
        username = Keychain.get("username")
        locked = biometricLock && token != nil
    }

    var isLoggedIn: Bool { token != nil && username != nil }

    /// `wss://host/ws` → `https://host`
    static func apiBase(fromRelay relay: String) -> URL {
        guard var comps = URLComponents(string: relay) else {
            return URL(string: "https://rdesk-relay.riki-api.online")!
        }
        comps.scheme = comps.scheme == "ws" ? "http" : "https"
        comps.path = ""
        comps.query = nil
        return comps.url ?? URL(string: "https://rdesk-relay.riki-api.online")!
    }

    func updateRelay(_ relay: String) {
        apiBase = AccountService.apiBase(fromRelay: relay)
    }

    func unlock() async {
        guard locked else { return }
        let ctx = LAContext()
        var err: NSError?
        guard ctx.canEvaluatePolicy(.deviceOwnerAuthentication, error: &err) else {
            locked = false
            return
        }
        do {
            let ok = try await ctx.evaluatePolicy(.deviceOwnerAuthentication,
                                                  localizedReason: "Unlock your DeskControl address book")
            if ok {
                locked = false
                await refresh()
            }
        } catch {
            lastError = error.localizedDescription
        }
    }

    func login(username: String, password: String, register: Bool) async {
        busy = true
        defer { busy = false }
        do {
            let body = try JSONSerialization.data(withJSONObject: ["username": username, "password": password])
            let json = try await request(register ? "/api/register" : "/api/login", method: "POST", body: body, auth: false)
            guard let t = json["token"] as? String else { throw APIError.message("No token in response") }
            token = t
            self.username = json["username"] as? String ?? username
            Keychain.set(t, for: "token")
            Keychain.set(self.username!, for: "username")
            devices = decodeDevices(json["devices"])
            lastError = nil
            if register { await refresh() }
        } catch {
            lastError = error.localizedDescription
        }
    }

    func logout() {
        token = nil
        username = nil
        devices = []
        Keychain.delete("token")
        Keychain.delete("username")
    }

    func refresh() async {
        guard token != nil, !locked else { return }
        do {
            let json = try await request("/api/devices", method: "GET")
            devices = decodeDevices(json["devices"])
            lastError = nil
        } catch APIError.unauthorized {
            logout()
            lastError = "Session expired — please sign in again."
        } catch {
            lastError = error.localizedDescription
        }
    }

    func save(_ device: SavedDevice) async {
        do {
            let body = try JSONEncoder().encode(device)
            let json = try await request("/api/devices", method: "POST", body: body)
            devices = decodeDevices(json["devices"])
        } catch {
            lastError = error.localizedDescription
        }
    }

    func delete(peerId: String) async {
        do {
            let q = peerId.addingPercentEncoding(withAllowedCharacters: .urlQueryAllowed) ?? peerId
            let json = try await request("/api/devices?peer_id=\(q)", method: "DELETE")
            devices = decodeDevices(json["devices"])
        } catch {
            lastError = error.localizedDescription
        }
    }

    // MARK: HTTP

    enum APIError: LocalizedError {
        case message(String)
        case unauthorized
        var errorDescription: String? {
            switch self {
            case .message(let m): return m
            case .unauthorized: return "Unauthorized"
            }
        }
    }

    private func decodeDevices(_ any: Any?) -> [SavedDevice] {
        guard let any, let data = try? JSONSerialization.data(withJSONObject: any),
              let list = try? JSONDecoder().decode([SavedDevice].self, from: data) else { return [] }
        return list.sorted { ($0.alias.isEmpty ? $0.peer_id : $0.alias).localizedCaseInsensitiveCompare($1.alias.isEmpty ? $1.peer_id : $1.alias) == .orderedAscending }
    }

    private func request(_ path: String, method: String, body: Data? = nil, auth: Bool = true) async throws -> [String: Any] {
        guard let url = URL(string: path, relativeTo: apiBase) else { throw APIError.message("Bad URL") }
        var req = URLRequest(url: url, timeoutInterval: 15)
        req.httpMethod = method
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        if auth, let token { req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization") }
        req.httpBody = body
        let (data, resp) = try await URLSession.shared.data(for: req)
        let status = (resp as? HTTPURLResponse)?.statusCode ?? 0
        let json = (try? JSONSerialization.jsonObject(with: data) as? [String: Any]) ?? [:]
        if status == 401 && auth { throw APIError.unauthorized }
        if !(200..<300).contains(status) {
            throw APIError.message(json["error"] as? String ?? "HTTP \(status)")
        }
        return json
    }
}
