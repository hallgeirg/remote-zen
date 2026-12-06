import Foundation
import Security
import SwiftUI

extension Host: Identifiable {}

/// App-wide state: the Rust core, saved hosts and the tailnet.
@MainActor
final class AppModel: ObservableObject {
    let core: Core
    @Published var hosts: [Host] = []
    @Published var tailnet = TailnetStatus(state: "Off", authUrl: nil, selfName: nil)
    @Published var peers: [TailnetPeer] = []
    @Published var errorMessage: String?
    private var poll: Task<Void, Never>?

    init() {
        let dir = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("RemoteZen", isDirectory: true)
        core = Core(dataDir: dir.path)
        hosts = core.hosts()
        if UserDefaults.standard.bool(forKey: "tailnetEnabled") { startTailnet() }
    }

    func reload() { hosts = core.hosts() }

    func save(_ h: Host) {
        do { try core.saveHost(host: h); reload() } catch { errorMessage = "\(error)" }
    }

    func delete(_ h: Host) {
        try? core.deleteHost(id: h.id)
        Keychain.delete(h.id + ".ssh")
        Keychain.delete(h.id + ".desktop")
        reload()
    }

    // MARK: tailnet

    func startTailnet() {
        UserDefaults.standard.set(true, forKey: "tailnetEnabled")
        do { try core.tailnetStart() } catch { errorMessage = "\(error)"; return }
        poll?.cancel()
        let core = self.core
        poll = Task { [weak self] in
            while !Task.isCancelled {
                let (st, ps) = await Task.detached { (core.tailnetStatus(), core.tailnetPeers()) }.value
                guard let self else { return }
                self.tailnet = st
                self.peers = ps
                try? await Task.sleep(for: .seconds(st.state == "Running" ? 5 : 1))
            }
        }
    }

    /// Saves a tailnet machine as a host, with Terminal/Desktop set from what answers on it.
    func addFromTailnet(_ p: TailnetPeer) async -> Host {
        let core = self.core
        let s = await Task.detached { core.tailnetScan(peer: p) }.value
        let desktop: DesktopKind = s.rdp ? .rdp : (s.vnc ? .vnc : .none)
        let h = Host(
            id: newHostId(), name: p.name, address: p.dnsName, tailnet: true,
            sshEnabled: s.ssh || desktop == .none, sshPort: 22, sshUser: "",
            desktop: desktop, desktopPort: s.rdp ? 3389 : 5900, desktopUser: "")
        save(h)
        return h
    }

    /// A host pointing at the built-in test VNC server, for trying the desktop view.
    func addTestScreen() {
        do {
            let port = try startTestVncServer(port: 5959)
            if !hosts.contains(where: { $0.address == "127.0.0.1" && $0.desktopPort == port }) {
                save(Host(id: newHostId(), name: "Test screen", address: "127.0.0.1", tailnet: false,
                          sshEnabled: false, sshPort: 22, sshUser: "", desktop: .vnc, desktopPort: port, desktopUser: ""))
            }
        } catch { errorMessage = "\(error)" }
    }
}

func newBlankHost() -> Host {
    Host(id: newHostId(), name: "", address: "", tailnet: false, sshEnabled: true, sshPort: 22, sshUser: "",
         desktop: .none, desktopPort: 5900, desktopUser: "")
}

/// Passwords, per host and kind ("<id>.ssh", "<id>.desktop"), in the Keychain.
enum Keychain {
    private static func query(_ key: String) -> [String: Any] {
        [kSecClass as String: kSecClassGenericPassword,
         kSecAttrService as String: "app.remotezen.passwords",
         kSecAttrAccount as String: key]
    }

    static func get(_ key: String) -> String? {
        var q = query(key)
        q[kSecReturnData as String] = true
        q[kSecMatchLimit as String] = kSecMatchLimitOne
        var out: AnyObject?
        guard SecItemCopyMatching(q as CFDictionary, &out) == errSecSuccess, let d = out as? Data else { return nil }
        return String(data: d, encoding: .utf8)
    }

    static func set(_ value: String, for key: String) {
        delete(key)
        var q = query(key)
        q[kSecValueData as String] = Data(value.utf8)
        q[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlock
        SecItemAdd(q as CFDictionary, nil)
    }

    static func delete(_ key: String) {
        SecItemDelete(query(key) as CFDictionary)
    }
}
