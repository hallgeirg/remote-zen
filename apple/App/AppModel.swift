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
        DataBackup.restoreIfMissing(in: dir)
        core = Core(dataDir: dir.path)
        hosts = core.hosts()
        if UserDefaults.standard.bool(forKey: "tailnetEnabled") { startTailnet() }
    }

    func reload() { hosts = core.hosts() }

    func save(_ h: Host) {
        do { try core.saveHost(host: h); reload(); backUp() } catch { errorMessage = "\(error)" }
    }

    /// Copies hosts, pins and the Tailscale login to the Keychain (see `DataBackup`).
    func backUp() {
        let dir = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("RemoteZen", isDirectory: true)
        DataBackup.save(from: dir)
    }

    func delete(_ h: Host) {
        try? core.deleteHost(id: h.id)
        Keychain.delete(h.id + ".ssh")
        Keychain.delete(h.id + ".desktop")
        reload()
        backUp()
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
                if st.state == "Running" && self.tailnet.state != "Running" { self.backUp() }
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

    /// The saved host for a tailnet device, if any.
    func host(for p: TailnetPeer) -> Host? { hosts.first { p.matches($0) } }

    /// Sidebar selection value for one of my own devices that has no saved host yet.
    static func peerSelection(_ p: TailnetPeer) -> String { "peer:" + p.dnsName }
    func peer(selection: String) -> TailnetPeer? {
        guard selection.hasPrefix("peer:") else { return nil }
        return peers.first { Self.peerSelection($0) == selection }
    }

    /// My own devices need no "Add": the first time one is opened it's saved as a
    /// host from what answers on it. Logins are asked on first connect and remembered.
    private var preparing: [String: Task<Host, Never>] = [:]
    func hostForOwnDevice(_ p: TailnetPeer) async -> Host {
        if let h = host(for: p) { return h }
        if let t = preparing[p.dnsName] { return await t.value }
        let t = Task { await addFromTailnet(p) }
        preparing[p.dnsName] = t
        let h = await t.value
        preparing[p.dnsName] = nil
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

extension TailnetPeer {
    /// Whether a saved host points at this device (by MagicDNS name, short name or IP).
    func matches(_ h: Host) -> Bool {
        let a = h.address.lowercased().trimmingCharacters(in: CharacterSet(charactersIn: "."))
        let d = dnsName.lowercased()
        return !a.isEmpty && (a == d || a == d.split(separator: ".").first.map(String.init) || a == ip)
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

/// Deleting the app wipes its folder: saved hosts, pinned certificates and the
/// Tailscale login. Keychain items survive that, so these small files are kept
/// there too and put back when a fresh install starts. Passwords are already in
/// the Keychain (`Keychain`), keyed by host id, so they line up again.
enum DataBackup {
    private static let files = ["hosts.json", "trust.txt", "tailscale/tailscaled.state"]

    private static func query(_ file: String) -> [String: Any] {
        [kSecClass as String: kSecClassGenericPassword,
         kSecAttrService as String: "app.remotezen.backup",
         kSecAttrAccount as String: file]
    }

    static func save(from dir: URL) {
        for f in files {
            guard let data = try? Data(contentsOf: dir.appendingPathComponent(f)), !data.isEmpty else { continue }
            let q = query(f)
            let attrs: [String: Any] = [kSecValueData as String: data]
            if SecItemUpdate(q as CFDictionary, attrs as CFDictionary) == errSecItemNotFound {
                var add = q
                add[kSecValueData as String] = data
                add[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlock
                SecItemAdd(add as CFDictionary, nil)
            }
        }
    }

    static func restoreIfMissing(in dir: URL) {
        for f in files {
            let url = dir.appendingPathComponent(f)
            guard !FileManager.default.fileExists(atPath: url.path) else { continue }
            var q = query(f)
            q[kSecReturnData as String] = true
            q[kSecMatchLimit as String] = kSecMatchLimitOne
            var out: AnyObject?
            guard SecItemCopyMatching(q as CFDictionary, &out) == errSecSuccess, let data = out as? Data else { continue }
            try? FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try? data.write(to: url, options: .atomic)
            // A restored Tailscale login means the tailnet was on: start it again.
            if f.hasPrefix("tailscale/") { UserDefaults.standard.set(true, forKey: "tailnetEnabled") }
        }
    }
}
