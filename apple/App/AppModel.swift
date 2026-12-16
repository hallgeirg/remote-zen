import Foundation
import Security
import SwiftUI
#if os(macOS)
import SystemConfiguration
#endif

extension Host: Identifiable {}

/// App-wide state: the Rust core, saved hosts and the tailnet.
@MainActor
final class AppModel: ObservableObject {
    let core: Core
    @Published var hosts: [Host] = []
    @Published var tailnet = TailnetStatus(state: "Off", authUrl: nil, selfName: nil)
    @Published var peers: [TailnetPeer] = []
    /// This computer's own Tailscale device (left out of `peers`).
    @Published var thisDevice: TailnetPeer?
    /// Tailnet devices left out of the lists: this computer, and iPhones, iPads and
    /// Apple TVs. Hosts saved for them earlier are left out too.
    @Published var hiddenPeers: [TailnetPeer] = []
    @Published var errorMessage: String?
    /// Open Terminal and Desktop sessions, across hosts; they keep running while another is shown.
    @Published var sessions: [OpenSession] = []
    private var poll: Task<Void, Never>?
    @Published var desktopSync: [String: DesktopSyncStatus] = [:]
    @Published var syncingLogins = false
    @Published var syncNotice: String?
    private var nextSync = Date.distantPast

    func refreshDesktopLogins(hostId: String? = nil, choice: String? = nil, force: Bool = false) {
        guard !syncingLogins, force || choice != nil || Date() >= nextSync else { return }
        syncingLogins = true
        nextSync = Date().addingTimeInterval(30)
        let core = self.core
        Task {
            defer { syncingLogins = false }
            do {
                let rows = try await Task.detached {
                    try core.refreshDesktopSync(hostId: hostId, choice: choice)
                }.value
                #if os(iOS)
                // The history and device registration belong to this phone only.
                var dir = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
                    .appendingPathComponent("RemoteZen/sync-v1", isDirectory: true)
                if FileManager.default.fileExists(atPath: dir.path) {
                    var flags = URLResourceValues()
                    flags.isExcludedFromBackup = true
                    try dir.setResourceValues(flags)
                }
                #endif
                desktopSync = Dictionary(rows.map { ($0.hostId, $0) }, uniquingKeysWith: { a, _ in a })
                syncNotice = nil
            } catch {
                syncNotice = "Desktop sync unavailable. Check Keychain access and the device setup."
            }
        }
    }

    init() {
        let dir = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("RemoteZen", isDirectory: true)
        DataBackup.restoreIfMissing(in: dir)
        core = Core(dataDir: dir.path)
        hosts = core.hosts()
        if UserDefaults.standard.bool(forKey: "tailnetEnabled") { startTailnet() }
        refreshDesktopLogins()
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

    // MARK: sessions

    /// Opens a session. Terminal always opens a new one (several per host are fine);
    /// Desktop returns the host's open desktop if there is one.
    func openSession(_ h: Host, _ kind: SessionKind) -> OpenSession {
        if kind == .desktop, let s = sessions.first(where: { $0.hostId == h.id && $0.kind == .desktop }) { return s }
        let n = sessions.filter { $0.hostId == h.id && $0.kind == kind }.count
        let m = SessionModel(host: h, kind: kind, model: self)
        let s = OpenSession(model: m, number: n + 1)
        sessions.append(s)
        m.start()
        return s
    }

    func closeSession(_ s: OpenSession) {
        s.model.close()
        sessions.removeAll { $0.id == s.id }
        detached.remove(s.id)
    }

    /// Sessions shown in a window of their own instead of the main window.
    @Published var detached: Set<String> = []

    /// What the main window shows: a session's id (a tab), a host's id, or a tailnet
    /// device's MagicDNS name. Here (not in the view) so the Session menu can switch tabs.
    @Published var selection: String?

    /// Shows the session `offset` tabs away from the one shown (wrapping around).
    func selectSession(offset: Int) {
        guard !sessions.isEmpty else { return }
        guard let i = sessions.firstIndex(where: { $0.id == selection }) else {
            selection = (offset > 0 ? sessions.first : sessions.last)?.id
            return
        }
        let n = sessions.count
        selection = sessions[((i + offset) % n + n) % n].id
    }

    /// Moves a tab to where another one is (drag and drop).
    func moveSession(_ id: String, to target: String) {
        guard id != target, let from = sessions.firstIndex(where: { $0.id == id }),
              let to = sessions.firstIndex(where: { $0.id == target }) else { return }
        let s = sessions.remove(at: from)
        sessions.insert(s, at: to)
    }

    /// Gives a session a name of its own; an empty name brings back the automatic one.
    func rename(_ s: OpenSession, to name: String) {
        let n = name.trimmingCharacters(in: .whitespacesAndNewlines)
        objectWillChange.send()
        s.model.customName = n.isEmpty ? nil : n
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
                if st.state == "Running" && self.tailnet.state != "Running" { self.backUp(); self.nextSync = .distantPast }
                self.tailnet = st
                // The computer this app runs on is no place to log in to: leave it out.
                let me = ThisDevice.current()
                self.thisDevice = ps.first(where: me.isThis)
                // Nor are iPhones, iPads and Apple TVs: they run no SSH, VNC or RDP server.
                self.hiddenPeers = ps.filter { me.isThis($0) || $0.isAppleMobile }
                self.peers = ps.filter { !me.isThis($0) && !$0.isAppleMobile }
                if st.state == "Running" {
                    #if os(iOS)
                    self.prepareDeviceSSH()
                    #endif
                    self.setUpOwnDevices()
                    self.refreshDesktopLogins()
                }
                try? await Task.sleep(for: .seconds(st.state == "Running" ? 5 : 1))
            }
        }
    }

    /// Saves a tailnet machine as a host, with Terminal/Desktop set from what answers on it.
    func addFromTailnet(_ p: TailnetPeer) async -> Host {
        let s = await scan(p)
        let desktop: DesktopKind = s.rdp ? .rdp : (s.vnc ? .vnc : .none)
        let h = Host(
            id: newHostId(), name: p.name, address: p.dnsName, tailnet: true,
            sshEnabled: s.ssh || desktop == .none, sshPort: 22, sshUser: "",
            desktop: desktop, desktopPort: s.rdp ? 3389 : 5900, desktopUser: "")
        save(h)
        return h
    }

    private func scan(_ p: TailnetPeer) async -> Services {
        let core = self.core
        return await Task.detached { core.tailnetScan(peer: p) }.value
    }

    /// The saved host for a tailnet device, if any.
    func host(for p: TailnetPeer) -> Host? { hosts.first { p.matches($0) } }

    #if os(iOS)
    private var checkedSSHSetup = false

    /// Only a one-time request in the paired app's container can provision a key.
    private func prepareDeviceSSH() {
        guard !checkedSSHSetup else { return }
        checkedSSHSetup = true
        var dir = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("RemoteZen/ssh-v1", isDirectory: true)
        guard FileManager.default.fileExists(atPath: dir.path) else { return }
        let core = self.core
        Task {
            do {
                var flags = URLResourceValues()
                flags.isExcludedFromBackup = true
                try dir.setResourceValues(flags)
                try await Task.detached { try core.prepareDeviceSsh() }.value
            } catch {
                errorMessage = "Could not finish SSH setup. Check the enrolled hosts and reopen Mobilzoom while unlocked."
            }
        }
    }
    #endif

    func terminalLabel(for host: Host) -> String {
        do {
            if let account = try core.terminalAccount(host: host) {
                return (account.deviceKey ? "SSH key" : "Tailscale SSH") + " as " + account.user
            }
        } catch {
            return "Check SSH setup"
        }
        let method = tailscaleSSHNode(for: host) == nil ? "SSH" : "Tailscale SSH"
        return method + (host.sshUser.isEmpty ? "" : " as " + host.sshUser)
    }

    func tailscaleSSHNode(for host: Host) -> String? {
        guard host.tailnet, host.sshEnabled, host.sshPort == 22 else { return nil }
        return peers.first {
            $0.mine && $0.tailscaleSsh && !$0.nodeId.isEmpty &&
            $0.dnsName.caseInsensitiveCompare(host.address) == .orderedSame
        }?.nodeId
    }

    // MARK: my own devices: set up by themselves

    /// Own devices being checked right now (by MagicDNS name).
    @Published private(set) var checking: Set<String> = []
    private var lastChecked: [String: Date] = [:]

    /// Every online device on my own Tailscale account becomes a host without any
    /// "Add": the app checks which of SSH, RDP and VNC answer and saves it. Devices
    /// where nothing answered yet (e.g. Screen Sharing off) are checked again every
    /// few minutes. Logins are asked on first connect and remembered.
    func setUpOwnDevices() {
        for p in peers where p.mine && p.online {
            let saved = host(for: p)
            if let h = saved, h.sshEnabled || h.desktop != .none { continue }
            if checking.contains(p.dnsName) { continue }
            if let t = lastChecked[p.dnsName], Date().timeIntervalSince(t) < 300 { continue }
            checking.insert(p.dnsName)
            lastChecked[p.dnsName] = Date()
            Task {
                let s = await scan(p)
                let desktop: DesktopKind = s.rdp ? .rdp : (s.vnc ? .vnc : .none)
                var h = host(for: p) ?? Host(
                    id: newHostId(), name: p.name, address: p.dnsName, tailnet: true,
                    sshEnabled: false, sshPort: 22, sshUser: "", desktop: .none, desktopPort: 5900, desktopUser: "")
                h.sshEnabled = s.ssh
                h.desktop = desktop
                h.desktopPort = s.rdp ? 3389 : 5900
                if saved == nil || s.ssh || desktop != .none { save(h) }
                checking.remove(p.dnsName)
            }
        }
    }

    /// Checks an own device again now (from the host screen).
    func checkAgain(_ h: Host) {
        guard let p = peers.first(where: { $0.matches(h) }) else { return }
        lastChecked[p.dnsName] = nil
        var cleared = h
        cleared.sshEnabled = false
        cleared.desktop = .none
        save(cleared)
        setUpOwnDevices()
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

/// One open session in the sidebar.
@MainActor
final class OpenSession: Identifiable {
    let id = "session:" + UUID().uuidString
    let model: SessionModel
    /// 1 for the first Terminal (or Desktop) to a host, 2 for the next…
    let number: Int
    var hostId: String { model.host.id }
    var kind: SessionKind { model.kind }
    init(model: SessionModel, number: Int) { self.model = model; self.number = number }

    var title: String { model.customName ?? automaticTitle }
    var automaticTitle: String {
        let h = model.host.name.isEmpty ? model.host.address : model.host.name
        let k = kind == .terminal ? "Terminal" : "Desktop"
        return "\(h) — \(k)\(number > 1 ? " \(number)" : "")"
    }
}

extension TailnetPeer {
    /// An iPhone, iPad or Apple TV: nothing on it can be logged in to remotely.
    var isAppleMobile: Bool { ["ios", "ipados", "tvos"].contains(os.lowercased()) }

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
        #if DEBUG
        // Crash-repro runs (RZ_AUTOTEST) pass passwords in the environment, not the Keychain.
        if ProcessInfo.processInfo.environment["RZ_AUTOTEST"] != nil {
            return ProcessInfo.processInfo.environment["RZ_PW_" + key.replacingOccurrences(of: "-", with: "_").replacingOccurrences(of: ".", with: "_")]
        }
        #endif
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

/// Recognizes this computer among the Tailscale devices: by the addresses of its own
/// network interfaces (the system Tailscale app's address is one of them while it's
/// connected), or by its host name. The app's own Tailscale node is in-process and
/// has no interface, and is already left out by the core.
struct ThisDevice {
    let addresses: Set<String>
    /// Names this computer goes by, normalised with `slug` (Mac only; iOS hides them).
    let names: Set<String>

    static func current() -> ThisDevice {
        var set = Set<String>()
        var list: UnsafeMutablePointer<ifaddrs>?
        if getifaddrs(&list) == 0, let first = list {
            var p: UnsafeMutablePointer<ifaddrs>? = first
            while let a = p {
                if let sa = a.pointee.ifa_addr, sa.pointee.sa_family == UInt8(AF_INET) || sa.pointee.sa_family == UInt8(AF_INET6) {
                    var host = [CChar](repeating: 0, count: Int(NI_MAXHOST))
                    let len = socklen_t(sa.pointee.sa_family == UInt8(AF_INET) ? MemoryLayout<sockaddr_in>.size : MemoryLayout<sockaddr_in6>.size)
                    if getnameinfo(sa, len, &host, socklen_t(host.count), nil, 0, NI_NUMERICHOST) == 0 {
                        set.insert(String(cString: host).split(separator: "%").first.map(String.init) ?? "")
                    }
                }
                p = a.pointee.ifa_next
            }
            freeifaddrs(first)
        }
        var names = Set<String>()
        #if os(macOS)
        // Tailscale on a Mac names the device after the computer name ("Erling's
        // MacBook Pro"); its MagicDNS label is that name lowercased with dashes.
        let raw: [String?] = [
            ProcessInfo.processInfo.hostName.split(separator: ".").first.map(String.init),
            SCDynamicStoreCopyComputerName(nil, nil) as String?,
            SCDynamicStoreCopyLocalHostName(nil) as String?,
        ]
        for n in raw.compactMap({ $0 }) {
            let s = slug(n)
            if !s.isEmpty && s != "localhost" { names.insert(s) }
        }
        #endif
        return ThisDevice(addresses: set, names: names)
    }

    /// "Erling’s MacBook Pro 16\" M1" → "erlings-macbook-pro-16-m1", as Tailscale does it.
    static func slug(_ s: String) -> String {
        var out = "", dash = false
        for ch in s.lowercased() {
            if "'’‘\"“”".contains(ch) { continue }
            if ch.isASCII && (ch.isLetter || ch.isNumber) {
                if dash && !out.isEmpty { out.append("-") }
                out.append(ch); dash = false
            } else { dash = true }
        }
        return out
    }

    func isThis(_ p: TailnetPeer) -> Bool {
        guard p.mine else { return false }
        if let ip = p.ip, addresses.contains(ip) { return true }
        if names.isEmpty { return false }
        if names.contains(Self.slug(p.name)) { return true }
        guard let label = p.dnsName.split(separator: ".").first.map({ Self.slug(String($0)) }) else { return false }
        if names.contains(label) { return true }
        // A name clash on the tailnet gets a number appended ("erlings-mac-mini-1").
        if let r = label.range(of: "-[0-9]+$", options: .regularExpression) {
            return names.contains(String(label[..<r.lowerBound]))
        }
        return false
    }
}
