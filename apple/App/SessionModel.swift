import Combine
import CoreGraphics
import Foundation

/// Connects a host's Terminal or Desktop and shows it. Handles the password
/// prompt (saved to the Keychain on success) and first-connection / changed
/// identity prompts from the trust store.
@MainActor
final class SessionModel: ObservableObject {
    enum Phase {
        case connecting
        case needsLogin(String?)
        /// The desktop refused because its screen is locked: ask for the SSH login to unlock it.
        case needsUnlock(String?)
        case trust(endpoint: String, fingerprint: String, changedFrom: String?)
        case failed(String)
        case terminal(TerminalController)
        case desktop(DesktopController)
        case ended(String?)
    }

    @Published var phase: Phase = .connecting
    #if os(iOS)
    @Published var adjustingZoom = false
    #endif
    /// A name given in the sidebar (Rename…), instead of "host — Terminal 2".
    @Published var customName: String?

    /// Files dropped on the desktop (copied to ~/Downloads on the host over SSH) or
    /// on the terminal (copied to the folder the shell is in).
    enum Upload: Equatable {
        case sending(fraction: Double, what: String)
        case done(String)
        case failed(String)
    }
    @Published var upload: Upload?
    /// A link a program in the terminal wants opened in a browser (`gh auth login`).
    @Published var linkRequest: URL?
    /// A file drag is over the desktop.
    @Published var dropTargeted = false
    /// Dropped files waiting for the SSH login (asked in a sheet).
    @Published var uploadNeedsLogin: UploadLogin?
    /// Dropped files waiting for the host's SSH login.
    struct UploadLogin: Identifiable {
        let id = UUID()
        var urls: [URL] = []
        var temporary = false
        let error: String?
    }

    // MARK: picture quality and displays (Macs)

    /// Capabilities of the connected desktop session (nil before connecting).
    @Published var capabilities: SessionCapabilities?
    /// Cached remote OS for this host, resolved off the main thread via `rz-core`
    /// and updated from `capabilities` once a desktop session connects.
    @Published private(set) var remoteOs: RemoteOs
    /// The remote Mac's displays (empty unless it has several) and the one shown (nil: all).
    @Published var displays: [RemoteDisplay] = []
    @Published var shownDisplay: UInt32?

    /// Remembered per host. Standard (Apple's adaptive picture) unless chosen otherwise.
    var quality: PictureQuality {
        get { UserDefaults.standard.string(forKey: "quality." + host.id) == "full" ? .full : .adaptive }
        set {
            objectWillChange.send()
            UserDefaults.standard.set(newValue == .full ? "full" : "adaptive", forKey: "quality." + host.id)
            if case .desktop(let c) = phase { c.session?.setQuality(quality: newValue) }
        }
    }

    /// Displays left to right, as offered in the menu.
    var orderedDisplays: [RemoteDisplay] {
        displays.sorted { ($0.x, $0.y) < ($1.x, $1.y) }
    }

    /// "Display 1: 2560 x 1440", in points (as the Mac's own settings show it).
    func displayTitle(_ d: RemoteDisplay) -> String {
        let n = (orderedDisplays.firstIndex { $0.id == d.id } ?? 0) + 1
        let p = points(d)
        return "Display \(n): \(Int(p.width.rounded())) x \(Int(p.height.rounded()))"
    }
    var allDisplaysTitle: String { displays.count == 2 ? "Both Displays" : "All Displays" }

    func points(_ d: RemoteDisplay) -> CGSize {
        let s = d.scale >= 1 ? d.scale : 1
        return CGSize(width: Double(d.width) / s, height: Double(d.height) / s)
    }

    /// What the Displays menu shows as chosen.
    enum DisplayChoice: Hashable { case all, one(UInt32), separate }
    /// Separate Windows (Mac): each display in a window of its own.
    @Published var separate = false
    var displayChoice: DisplayChoice { separate ? .separate : shownDisplay.map { .one($0) } ?? .all }
    func choose(_ choice: DisplayChoice) {
        switch choice {
        case .all: showDisplay(nil)
        case .one(let id): showDisplay(id)
        case .separate: showSeparate()
        }
    }

    #if os(macOS)
    let displayWindows = DisplayWindows()
    private var separateCrops: [CGRect] = []
    #endif

    /// Separate Windows: all displays come as one picture; this window shows the main
    /// display and each other display gets a window of its own.
    func showSeparate() {
        #if os(macOS)
        guard case .desktop(let c) = phase, displays.count > 1 else { return }
        if shownDisplay != nil { c.session?.setDisplay(id: nil) }
        separate = true
        UserDefaults.standard.set("separate", forKey: "display." + host.id)
        layoutSeparate(force: true)
        #endif
    }

    #if os(macOS)
    private func layoutSeparate(force: Bool = false) {
        guard separate, case .desktop(let c) = phase, let main = displays.first(where: \.main) ?? orderedDisplays.first else { return }
        func rect(_ d: RemoteDisplay) -> CGRect { CGRect(x: Int(d.fbX), y: Int(d.fbY), width: Int(d.width), height: Int(d.height)) }
        let others = orderedDisplays.filter { $0.id != main.id }
        let crops = [rect(main)] + others.map(rect)
        c.primaryCrop = rect(main)
        if !force && crops == separateCrops && displayWindows.isOpen { return }
        separateCrops = crops
        let name = host.name.isEmpty ? host.address : host.name
        let mainId = main.id
        displayWindows.onUserClosed = { [weak self] in self?.showDisplay(mainId) }
        displayWindows.open(others.map { .init(title: "\(name) — \(displayTitle($0))", crop: rect($0), points: points($0)) }, controller: c)
    }
    #endif

    private func endSeparate() {
        guard separate else { return }
        separate = false
        #if os(macOS)
        separateCrops = []
        displayWindows.closeAll()
        if case .desktop(let c) = phase { c.primaryCrop = nil }
        #endif
    }

    /// Shows one display (nil: all side by side) and remembers the choice for this host.
    func showDisplay(_ id: UInt32?) {
        guard case .desktop(let c) = phase else { return }
        endSeparate()
        c.session?.setDisplay(id: id)
        let key = "display." + host.id
        if let id, let i = orderedDisplays.firstIndex(where: { $0.id == id }) {
            // Ids change when the display setup does; the place in the row doesn't.
            UserDefaults.standard.set(orderedDisplays[i].main ? "main" : "index:\(i)", forKey: key)
        } else {
            UserDefaults.standard.set("all", forKey: key)
        }
    }

    /// The previous / next display, "All Displays" included.
    func switchDisplay(_ step: Int) {
        let choices: [UInt32?] = [nil] + orderedDisplays.map(\.id)
        guard choices.count > 2 else { return }
        let i = choices.firstIndex(of: shownDisplay) ?? 0
        showDisplay(choices[(i + step + choices.count) % choices.count])
    }

    private var displayRestored = false

    private func displaysChanged(_ list: [RemoteDisplay], _ shown: UInt32?) {
        displays = list.count > 1 ? list : []
        shownDisplay = shown
        if separate && displays.isEmpty { endSeparate() }
        #if os(macOS)
        if separate { layoutSeparate() }
        #endif
        // The first time a Mac with several displays shows up: the display chosen last time.
        guard !displayRestored, displays.count > 1 else { return }
        displayRestored = true
        let saved = UserDefaults.standard.string(forKey: "display." + host.id)
        #if os(macOS)
        if saved == "separate" { showSeparate(); return }
        #endif
        let want: UInt32?
        switch saved {
        case "separate": want = nil
        case nil, "all": want = nil
        case "main": want = orderedDisplays.first(where: \.main)?.id
        case let s?:
            let i = Int(s.dropFirst("index:".count)) ?? -1
            want = orderedDisplays.indices.contains(i) ? orderedDisplays[i].id : nil
        }
        if want != shown, saved != nil { showDisplay(want) }
    }

    // MARK: special keys

    /// The Mac's major macOS version, once read over SSH (Launchpad became Apps in macOS 26).
    @Published var macMajor: Int?
    /// "Apps" on macOS 26 and later (and while the version isn't known), "Launchpad" before.
    var appsTitle: String { (macMajor ?? 26) >= 26 ? "Apps" : "Launchpad" }

    /// Opens the Mac's app grid: Apps (macOS 26+) or Launchpad. Neither has a keyboard
    /// shortcut, so rz-core tries SSH when a login is available, else Spotlight types it.
    func openApps(_ c: DesktopController) {
        let name = appsTitle
        guard let session = c.session else { spotlight(name, c); return }
        Task {
            let opened = await Task.detached { session.openAppGrid() }.value
            if !opened { spotlight(name, c) }
        }
    }

    private func spotlight(_ name: String, _ c: DesktopController) {
        c.chord([Hid.superKey, Hid.space])
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.6) {
            c.typeText(name)
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.8) { c.chord([Hid.enter]) }
        }
    }

    // MARK: Mac clipboard

    /// macOS Screen Sharing ignores VNC's clipboard messages, so for a Mac the
    /// clipboard goes over SSH instead: pbcopy before a paste, pbpaste after a copy.
    private var clipboardHintShown = false

    private func pushMacClipboard(_ text: String, _ done: @escaping () -> Void) {
        let b64 = Data(text.utf8).base64EncodedString()
        let os = capabilities?.remoteOs ?? remoteOs
        let login = resolveSshLogin(
            host: host,
            os: os,
            sshPassword: Keychain.get(host.id + ".ssh"),
            desktopPassword: desktopPassword ?? Keychain.get(host.id + ".desktop")
        )
        guard let login, b64.count < 400_000 else {
            if login == nil { macClipboardUnavailable() }
            done()
            return
        }
        var target = host
        target.sshUser = login.user
        let targetHost = target
        let core = self.core
        Task {
            do {
                _ = try await Task.detached {
                    try core.sshCommand(host: targetHost, sshPassword: login.password, command: "printf %s '\(b64)' | base64 -D | LANG=en_US.UTF-8 pbcopy")
                }.value
            } catch {
                macClipboardUnavailable()
            }
            done()
        }
    }

    private func pullMacClipboard(_ c: DesktopController) {
        let os = capabilities?.remoteOs ?? remoteOs
        guard let login = resolveSshLogin(
            host: host,
            os: os,
            sshPassword: Keychain.get(host.id + ".ssh"),
            desktopPassword: desktopPassword ?? Keychain.get(host.id + ".desktop")
        ) else { return }
        var target = host
        target.sshUser = login.user
        let targetHost = target
        let core = self.core
        Task {
            let t = try? await Task.detached {
                try core.sshCommand(host: targetHost, sshPassword: login.password, command: "LANG=en_US.UTF-8 pbpaste 2>/dev/null")
            }.value
            if let t, !t.isEmpty { c.clipboard(text: t) }
        }
    }

    private func macClipboardUnavailable() {
        guard !clipboardHintShown else { return }
        clipboardHintShown = true
        upload = .failed("Copy and paste with a Mac goes over SSH. Turn on Remote Login on \(host.name.isEmpty ? host.address : host.name) (System Settings, General, Sharing), then connect again.")
    }

    var host: Host
    let kind: SessionKind
    private let core: Core
    private let model: AppModel
    private var typedPassword: String?
    /// Set by `unlockAndConnect` for the connection that follows it.
    private var unlockedJustNow = false
    /// The password the desktop connected with (on a Mac, its macOS account).
    private var desktopPassword: String?
    private var remember = true
    /// The tab was closed: a connection that arrives later is closed at once.
    private var closed = false
    /// The connection being opened (or the screen being unlocked) for this tab.
    private var connecting: Task<Void, Never>?
    /// Background lookup of `core.remoteOs(host:)` so SwiftUI views never call libtailscale on the main thread.
    private var remoteOsTask: Task<Void, Never>?

    init(host: Host, kind: SessionKind, model: AppModel) {
        self.host = host
        self.kind = kind
        self.model = model
        core = model.core
        remoteOs = host.desktop == .rdp || host.desktopUser.isEmpty ? .linux : .mac
        refreshRemoteOs()
    }

    private func refreshRemoteOs() {
        guard !closed else { return }
        remoteOsTask?.cancel()
        let (core, host) = (self.core, self.host)
        remoteOsTask = Task { [weak self] in
            let os = await Task.detached { core.remoteOs(host: host) }.value
            guard let self, !self.closed, !Task.isCancelled else { return }
            if self.capabilities == nil { self.remoteOs = os }
        }
    }

    var keychainKey: String { host.id + (kind == .terminal ? ".ssh" : ".desktop") }
    var user: String { kind == .terminal ? host.sshUser : host.desktopUser }

    /// Saves a login on the host's current record and takes that record as this
    /// session's copy (see `AppModel.setLogin`).
    private func saveLogin(ssh: String? = nil, desktop: String? = nil) {
        if let h = model.setLogin(hostId: host.id, sshUser: ssh, desktopUser: desktop) {
            host = h
        } else {
            if let ssh { host.sshUser = ssh }
            if let desktop { host.desktopUser = desktop }
        }
        if capabilities == nil { refreshRemoteOs() }
    }
    /// VNC servers without a login (or with only a VNC password) are tried without asking first.
    private var mayNeedNoPassword: Bool { kind == .desktop && host.desktop == .vnc && host.desktopUser.isEmpty }

    func start() {
        let saved = Keychain.get(keychainKey)
        if saved == nil && !mayNeedNoPassword || (kind == .terminal && host.sshUser.isEmpty) {
            phase = .needsLogin(nil)
            return
        }
        connect(password: saved)
    }

    func login(user: String, password: String, remember: Bool) {
        if user != self.user {
            if kind == .terminal { saveLogin(ssh: user) } else { saveLogin(desktop: user) }
        }
        typedPassword = password
        self.remember = remember
        connect(password: password)
    }

    func accept(endpoint: String, fingerprint: String) {
        do { try core.trust(endpoint: endpoint, fingerprint: fingerprint) } catch { phase = .failed("\(error)"); return }
        connect(password: typedPassword ?? Keychain.get(keychainKey))
    }

    func connect(password: String?) {
        guard !closed else { return }
        phase = .connecting
        connecting?.cancel()
        let (core, host, kind) = (self.core, self.host, self.kind)
        connecting = Task {
            do {
                switch kind {
                case .terminal:
                    let c = TerminalController()
                    c.onClosed = { [weak self] r in
                        guard let self, !self.closed else { return }
                        self.phase = .ended(r)
                    }
                    c.onOpenLink = { [weak self] url in self?.linkRequest = url }
                    c.onDropTargeted = { [weak self] t in self?.dropTargeted = t }
                    c.onDropFiles = { [weak self] urls, temporary in self?.upload(urls, temporary: temporary) }
                    let s = try await Task.detached {
                        try core.openTerminal(host: host, password: password, privateKey: nil, cols: 100, rows: 30, view: c)
                    }.value
                    // The tab was closed, or a newer connect replaced this one, while
                    // connecting: nobody would close this session, and it and its
                    // controller would keep each other alive.
                    guard !closed, !Task.isCancelled else { s.close(); return }
                    c.session = s
                    phase = .terminal(c)
                case .desktop:
                    #if os(iOS)
                    adjustingZoom = false
                    #endif
                    let c = DesktopController()
                    let afterUnlock = unlockedJustNow
                    unlockedJustNow = false
                    c.onClosed = { [weak self] reason in
                        guard let self, !self.closed else { return }
                        self.endSeparate()
                        switch reason {
                        case .screenLocked(let message):
                            // GNOME won't share a locked screen; unlocking needs the SSH login.
                            if self.host.sshEnabled {
                                // Straight after an unlock that reported success, say so
                                // rather than showing the same form again without a word.
                                self.phase = .needsUnlock(afterUnlock ? "The screen is still locked: it refused to share after the unlock. Unlock it at the computer, or log in over SSH as the user whose session it is." : nil)
                            } else {
                                self.phase = .ended(message)
                            }
                        case .ended(let message):
                            self.phase = .ended(message)
                        }
                    }
                    // The SSH login (if saved) lets the core unlock a locked Linux
                    // desktop before RDP; GNOME won't share a locked screen.
                    let sshPassword = host.sshEnabled ? Keychain.get(host.id + ".ssh") : nil
                    let quality = self.quality
                    c.onDisplays = { [weak self] list, shown in self?.displaysChanged(list, shown) }
                    c.onSwitchDisplay = { [weak self] step in self?.switchDisplay(step) }
                    let s = try await Task.detached {
                        try core.openDesktop(host: host, password: password, sshPassword: sshPassword, width: 1920, height: 1080, quality: quality, view: c)
                    }.value
                    guard !closed, !Task.isCancelled else { s.close(); return }
                    c.session = s
                    let caps = s.capabilities()
                    capabilities = caps
                    remoteOs = caps.remoteOs
                    c.commandIsControl = caps.commandIsControl
                    if caps.clipboard == .macOverSsh {
                        desktopPassword = password
                        c.setRemoteClipboard = { [weak self] text, done in
                            guard let self else { return done() }
                            self.pushMacClipboard(text, done)
                        }
                        c.readRemoteClipboard = { [weak self, weak c] in
                            guard let self, let c else { return }
                            self.pullMacClipboard(c)
                        }
                    }
                    c.startClipboardSync()
                    c.onDropTargeted = { [weak self] t in self?.dropTargeted = t }
                    c.onDropFiles = { [weak self] urls, temporary in self?.upload(urls, temporary: temporary) }
                    if caps.remoteOs == .mac {
                        Task { [weak self] in
                            let major = await Task.detached { s.macMajorVersion() }.value
                            guard let self, !self.closed else { return }
                            if let major { self.macMajor = Int(major) }
                        }
                    }
                    phase = .desktop(c)
                }
                if let pw = typedPassword, remember { Keychain.set(pw, for: keychainKey) }
            } catch let e as CoreError {
                // A closed tab, or a connect a newer one replaced, shows nothing
                // and keeps the saved password.
                guard !closed, !Task.isCancelled else { return }
                switch e {
                case .UnknownIdentity(let endpoint, let fp):
                    phase = .trust(endpoint: endpoint, fingerprint: fp, changedFrom: nil)
                case .IdentityChanged(let endpoint, let pinned, let presented):
                    phase = .trust(endpoint: endpoint, fingerprint: presented, changedFrom: pinned)
                case .AuthFailed(let m):
                    Keychain.delete(keychainKey)
                    phase = .needsLogin(m)
                case .Connection(let m):
                    phase = .failed(m)
                }
            } catch {
                guard !closed, !Task.isCancelled else { return }
                phase = .failed("\(error)")
            }
        }
    }

    /// Unlocks the screen over SSH, then connects the desktop again.
    func unlockAndConnect(user: String, password: String, remember: Bool) {
        if user != host.sshUser { saveLogin(ssh: user) }
        guard !closed else { return }
        phase = .connecting
        connecting?.cancel()
        let (core, host) = (self.core, self.host)
        connecting = Task {
            do {
                try await Task.detached { try core.unlockDesktop(host: host, sshPassword: password) }.value
                guard !closed, !Task.isCancelled else { return }
                if remember { Keychain.set(password, for: host.id + ".ssh") }
                unlockedJustNow = true
                connect(password: typedPassword ?? Keychain.get(keychainKey))
            } catch CoreError.AuthFailed(let m) {
                if !closed, !Task.isCancelled { phase = .needsUnlock(m) }
            } catch CoreError.Connection(let m) {
                if !closed, !Task.isCancelled { phase = .needsUnlock(m) }
            } catch {
                if !closed, !Task.isCancelled { phase = .needsUnlock("\(error)") }
            }
        }
    }

    // MARK: uploads

    /// Connected, and files can go there: the terminal itself, or the desktop's host over SSH.
    var canUpload: Bool {
        switch phase {
        case .terminal: true
        case .desktop: host.sshEnabled
        default: false
        }
    }

    func upload(_ urls: [URL], temporary: Bool) {
        if case .sending = upload { // one batch at a time
            if temporary { discard(urls) }
            return
        }
        if case .terminal(let c) = phase {
            guard let t = c.session else { return }
            send(urls, temporary: temporary) { progress in
                try t.uploadFiles(paths: urls.map(\.path), progress: progress)
            }
            return
        }
        guard host.sshEnabled else {
            upload = .failed("Uploading files uses SSH. Turn on Terminal (SSH) for this host with Edit Host…, and Remote Login on the machine.")
            if temporary { discard(urls) }
            return
        }
        let os = capabilities?.remoteOs ?? remoteOs
        guard let login = resolveSshLogin(
            host: host,
            os: os,
            sshPassword: Keychain.get(host.id + ".ssh"),
            desktopPassword: desktopPassword ?? Keychain.get(host.id + ".desktop")
        ) else {
            uploadNeedsLogin = UploadLogin(urls: urls, temporary: temporary, error: nil)
            return
        }
        var target = host
        target.sshUser = login.user
        send(urls, temporary: temporary, to: target, password: login.password, remember: false)
    }

    func uploadLogin(_ pending: UploadLogin, user: String, password: String, remember: Bool) {
        uploadNeedsLogin = nil
        if user != host.sshUser { saveLogin(ssh: user) }
        send(pending.urls, temporary: pending.temporary, to: host, password: password, remember: remember)
    }

    func cancelUploadLogin() {
        if let p = uploadNeedsLogin, p.temporary { discard(p.urls) }
        uploadNeedsLogin = nil
    }

    private func send(_ urls: [URL], temporary: Bool, to host: Host, password: String, remember: Bool) {
        let core = self.core
        send(urls, temporary: temporary) { progress in
            _ = try core.uploadFiles(host: host, sshPassword: password, paths: urls.map(\.path), progress: progress)
            if remember { Keychain.set(password, for: host.id + ".ssh") }
            return "Downloads"
        }
    }

    /// Runs `work` (in the background; it returns the folder the files went to) with
    /// a progress bar, then says where they landed.
    private func send(_ urls: [URL], temporary: Bool, work: @escaping @Sendable (UploadReporter) throws -> String) {
        let what = urls.count == 1 ? urls[0].lastPathComponent : "\(urls.count) items"
        upload = .sending(fraction: 0, what: what)
        let reporter = UploadReporter { [weak self] sent, total in
            Task { @MainActor in
                guard let self, case .sending = self.upload else { return }
                self.upload = .sending(fraction: total > 0 ? Double(sent) / Double(total) : 0, what: what)
            }
        }
        let scoped = urls.map { $0.startAccessingSecurityScopedResource() }
        Task {
            var retrying = false
            defer {
                for (u, s) in zip(urls, scoped) where s { u.stopAccessingSecurityScopedResource() }
                if temporary && !retrying { discard(urls) }
            }
            do {
                let folder = try await Task.detached { try work(reporter) }.value
                upload = .done("\(what) copied to \(folder) on \(host.name.isEmpty ? host.address : host.name)")
                try? await Task.sleep(for: .seconds(5))
                if case .done = upload { upload = nil }
            } catch CoreError.AuthFailed(let m) {
                Keychain.delete(host.id + ".ssh")
                upload = nil
                retrying = true // keep temporary copies for the retry
                uploadNeedsLogin = UploadLogin(urls: urls, temporary: temporary, error: m)
            } catch {
                upload = .failed("Couldn't upload \(what): \(error)")
            }
        }
    }

    private func discard(_ urls: [URL]) {
        for u in urls { try? FileManager.default.removeItem(at: u.deletingLastPathComponent()) }
    }

    func close() {
        closed = true
        connecting?.cancel()
        connecting = nil
        remoteOsTask?.cancel()
        remoteOsTask = nil
        switch phase {
        case .terminal(let c): c.session?.close()
        case .desktop(let c): c.stopClipboardSync(); endSeparate(); c.session?.close()
        default: break
        }
    }
}

/// Bridges the core's upload progress (background thread) to a closure.
final class UploadReporter: UploadProgress, @unchecked Sendable {
    private let f: (UInt64, UInt64) -> Void
    init(_ f: @escaping (UInt64, UInt64) -> Void) { self.f = f }
    func progress(sent: UInt64, total: UInt64) { f(sent, total) }
}
