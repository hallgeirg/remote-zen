import SwiftUI
import UniformTypeIdentifiers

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

struct SessionScreen: View {
    @ObservedObject var session: SessionModel
    /// Shown and focused (other open sessions stay connected in the background).
    let active: Bool
    /// Moves the session into a window of its own (nil: not offered here).
    var onDetach: (() -> Void)? = nil
    /// Puts a detached session back into the main window (nil: not offered here).
    var onAttach: (() -> Void)? = nil
    let onClose: () -> Void

    var body: some View {
        SessionBody(session: session, active: active, onDetach: onDetach, onAttach: onAttach, onClose: onClose)
    }
}

private struct SessionBody: View {
    @ObservedObject var session: SessionModel
    let active: Bool
    let onDetach: (() -> Void)?
    let onAttach: (() -> Void)?
    let onClose: () -> Void
    @AppStorage("showSideKeys") private var showSideKeys = true
    @State private var user = ""
    @State private var password = ""
    @State private var remember = true
    @State private var importing = false
    #if os(iOS)
    /// Desktop sessions full screen: only the left bar stays (with a button back).
    @AppStorage("desktopFullScreen") private var fullScreen = false
    #endif

    var body: some View {
        content
            .fileImporter(isPresented: $importing, allowedContentTypes: [.item], allowsMultipleSelection: true) { result in
                if case .success(let urls) = result, !urls.isEmpty { session.upload(urls, temporary: false) }
            }
            .toolbar {
                if active {
                    if case .desktop = session.phase {
                        ToolbarItem {
                            Button { showSideKeys.toggle() } label: { Label(showSideKeys ? "Hide Special Keys" : "Show Special Keys", systemImage: "sidebar.left") }
                                .help(showSideKeys ? "Hide the special keys bar" : "Show the special keys bar")
                        }
                    }
                    if case .desktop = session.phase, session.capabilities?.macScreenSharing == true {
                        ToolbarItem {
                            Menu {
                                Picker("Picture", selection: Binding(get: { session.quality }, set: { session.quality = $0 })) {
                                    Text("Standard (fast, adapts to the connection)").tag(PictureQuality.adaptive)
                                    Text("Full Quality (every pixel, much more data)").tag(PictureQuality.full)
                                }
                                .pickerStyle(.inline)
                            } label: {
                                Label("Picture", systemImage: "photo")
                            }
                            .help("Picture quality")
                        }
                    }
                    if case .desktop = session.phase, !session.displays.isEmpty {
                        ToolbarItem {
                            displaysMenu
                        }
                    }
                    if session.canUpload {
                        ToolbarItem {
                            Button { importing = true } label: { Label("Upload Files", systemImage: "square.and.arrow.up") }
                                .help(session.kind == .terminal ? "Copy files to the terminal's current folder" : "Copy files to Downloads on the remote machine")
                        }
                    }
                    if let onDetach {
                        ToolbarItem {
                            Button { onDetach() } label: { Label("Open in New Window", systemImage: "macwindow.badge.plus") }
                                .help("Move this session into a window of its own")
                        }
                    }
                    if let onAttach {
                        ToolbarItem {
                            Button { onAttach() } label: { Label("Back to Main Window", systemImage: "rectangle.on.rectangle") }
                                .help("Put this session back into the main window")
                        }
                    }
                    ToolbarItem {
                        Button { onClose() } label: { Label("Disconnect", systemImage: "xmark.circle") }
                    }
                    #if os(iOS)
                    if case .desktop(let c) = session.phase {
                        if !showSideKeys {
                            ToolbarItem {
                                Button { session.adjustingZoom.toggle() } label: {
                                    Label("Zoom Desktop", systemImage: "plus.magnifyingglass")
                                }
                            }
                        }
                        ToolbarItem {
                            Button { toggleKeyboard(c) } label: { Label("Keyboard", systemImage: "keyboard") }
                        }
                        ToolbarItem {
                            Button { fullScreen = true } label: { Label("Full Screen", systemImage: "arrow.up.left.and.arrow.down.right") }
                        }
                    }
                    #endif
                }
            }
    }

    /// A Mac's displays, as Screens shows them: all together, one of them, or each in
    /// a window of its own (Mac), each with a small picture of the layout.
    private var displaysMenu: some View {
        let list = session.orderedDisplays
        let choice = Binding(get: { session.displayChoice }, set: { session.choose($0) })
        return Menu {
            Picker("Displays", selection: choice) {
                Label { Text(session.allDisplaysTitle) } icon: { displayLayoutIcon(list) { _ in true } }
                    .tag(SessionModel.DisplayChoice.all)
            }
            .pickerStyle(.inline)
            Picker("Display", selection: choice) {
                ForEach(list, id: \.id) { d in
                    Label { Text(session.displayTitle(d)) } icon: { displayLayoutIcon(list) { $0.id == d.id } }
                        .tag(SessionModel.DisplayChoice.one(d.id))
                }
            }
            .pickerStyle(.inline)
            #if os(macOS)
            Picker("Windows", selection: choice) {
                Label { Text("Separate Windows") } icon: { displayLayoutIcon(list, spread: true) { _ in true } }
                    .tag(SessionModel.DisplayChoice.separate)
            }
            .pickerStyle(.inline)
            #endif
        } label: {
            Label("Displays", systemImage: "display")
        }
        .labelStyle(.titleAndIcon)
        .help("Which of the Mac's displays to show (Command-Option-Left/Right Arrow switches)")
    }

    /// Full screen and showing this desktop: the app's bars make way for it.
    private var immersive: Bool {
        #if os(iOS)
        fullScreen
        #else
        false
        #endif
    }

    /// Nil on the Mac, where the window has its own full screen.
    private var showControls: (() -> Void)? {
        #if os(iOS)
        { fullScreen = false }
        #else
        nil
        #endif
    }

    @ViewBuilder private var content: some View {
        switch session.phase {
        case .connecting:
            VStack(spacing: 12) {
                ProgressView()
                Text("Connecting to \(session.host.address)…").foregroundStyle(.secondary)
            }
        case .needsLogin(let error):
            Form {
                Section {
                    TextField("User", text: $user).autocorrectionDisabled()
                        #if os(iOS)
                        .textInputAutocapitalization(.never)
                        #endif
                    SecureField("Password", text: $password)
                    Toggle("Remember in Keychain", isOn: $remember)
                } header: {
                    Text(session.kind == .terminal ? "Log in to \(session.host.address) (SSH)" :
                            session.host.desktop == .rdp ? "Log in to \(session.host.address) (RDP)" :
                            session.remoteOs == .mac ? "Log in to \(session.host.address) (your Mac account, or leave User empty for a VNC password)" :
                            "Log in to \(session.host.address) (your account on it, or leave User empty for a VNC password)")
                } footer: {
                    if let error { Text(error).foregroundStyle(.red) }
                }
                Button("Connect") { session.login(user: user, password: password, remember: remember) }
                    .keyboardShortcut(.defaultAction)
                    .disabled(session.kind == .terminal && user.isEmpty)
            }
            .formStyle(.grouped)
            .frame(maxWidth: 520)
            // The same account is usually used for SSH and the desktop.
            .onAppear { user = session.user.isEmpty ? (session.kind == .terminal ? session.host.desktopUser : session.host.sshUser) : session.user }
        case .needsUnlock(let error):
            Form {
                Section {
                    TextField("User", text: $user).autocorrectionDisabled()
                        #if os(iOS)
                        .textInputAutocapitalization(.never)
                        #endif
                    SecureField("Password", text: $password)
                    Toggle("Remember in Keychain", isOn: $remember)
                } header: {
                    Text("\(session.host.name)'s screen is locked. Log in over SSH to unlock it")
                } footer: {
                    if let error { Text(error).foregroundStyle(.red) }
                    else { Text("Your account on \(session.host.address). With Remember on, Remote Zen unlocks it by itself next time.") }
                }
                Button("Unlock and Connect") { session.unlockAndConnect(user: user, password: password, remember: remember) }
                    .keyboardShortcut(.defaultAction)
                    .disabled(user.isEmpty || password.isEmpty)
            }
            .formStyle(.grouped)
            .frame(maxWidth: 520)
            .onAppear {
                user = session.host.sshUser.isEmpty ? session.host.desktopUser : session.host.sshUser
                password = ""
            }
        case .trust(let endpoint, let fp, let changedFrom):
            VStack(alignment: .leading, spacing: 14) {
                Label(changedFrom == nil ? "First connection to this machine" : "This machine's identity changed",
                      systemImage: changedFrom == nil ? "lock.shield" : "exclamationmark.triangle.fill")
                    .font(.title2.bold())
                    .foregroundStyle(changedFrom == nil ? Color.primary : Color.orange)
                Text(changedFrom == nil
                     ? "Check that this fingerprint matches the one the machine shows. You'll only be asked once, on all your devices."
                     : "It may have been reinstalled, or someone may be in between. Only continue if you know why it changed.")
                    .foregroundStyle(.secondary)
                Text(endpoint).font(.callout.monospaced())
                Text(fp).font(.callout.monospaced()).textSelection(.enabled)
                if let old = changedFrom {
                    Text("Before: \(old)").font(.caption.monospaced()).foregroundStyle(.secondary)
                }
                HStack {
                    Button("Cancel", role: .cancel, action: onClose)
                    Button(changedFrom == nil ? "Trust and Connect" : "Trust New Identity") {
                        session.accept(endpoint: endpoint, fingerprint: fp)
                    }
                    .buttonStyle(.borderedProminent)
                    .tint(changedFrom == nil ? .accentColor : .orange)
                }
            }
            .padding(28)
            .frame(maxWidth: 560)
        case .failed(let m):
            EmptyState {
                Label("Couldn't connect", systemImage: "bolt.horizontal.circle")
            } description: { Text(m) } actions: {
                Button("Try Again") { session.start() }
            }
        case .ended(let reason):
            EmptyState {
                Label("Disconnected", systemImage: "powerplug")
            } description: { Text(reason ?? "The session ended.") } actions: {
                Button("Reconnect") { session.start() }
            }
        case .terminal(let c):
            TerminalHostView(controller: c, active: active)
                #if os(macOS)
                .padding(4)
                #endif
                .background(Color.black)
                .overlay { if session.dropTargeted { DropHint(session: session) } }
                .overlay(alignment: .bottom) {
                    VStack(spacing: 8) {
                        UploadBanner(session: session)
                        LinkRequestBanner(session: session)
                    }
                }
        case .desktop(let c):
            HStack(spacing: 0) {
                if showSideKeys || immersive { SideKeys(controller: c, session: session, immersive: immersive, onShowControls: showControls) }
                #if os(iOS)
                ZoomableDesktop(controller: c, active: active, immersive: immersive, adjustingZoom: $session.adjustingZoom)
                #else
                DesktopHostView(controller: c, active: active)
                    .ignoresSafeArea(edges: [.bottom, .trailing])
                #endif
            }
                .ignoresSafeArea(edges: .bottom)
                .background { Color.black.ignoresSafeArea() }
                .preference(key: HidesAppChrome.self, value: active && immersive)
                .overlay { if session.dropTargeted { DropHint(session: session) } }
                .overlay(alignment: .bottom) { UploadBanner(session: session) }
                .sheet(item: $session.uploadNeedsLogin) { pending in
                    UploadLoginSheet(session: session, pending: pending)
                }
        }
    }
}

/// Bridges the core's upload progress (background thread) to a closure.
final class UploadReporter: UploadProgress, @unchecked Sendable {
    private let f: (UInt64, UInt64) -> Void
    init(_ f: @escaping (UInt64, UInt64) -> Void) { self.f = f }
    func progress(sent: UInt64, total: UInt64) { f(sent, total) }
}

private struct DropHint: View {
    @ObservedObject var session: SessionModel
    var body: some View {
        let host = session.host
        let name = host.name.isEmpty ? host.address : host.name
        ZStack {
            RoundedRectangle(cornerRadius: 12)
                .strokeBorder(Color.accentColor, style: StrokeStyle(lineWidth: 4, dash: [10, 6]))
                .background(Color.accentColor.opacity(0.12))
            Label(session.kind == .terminal ? "Drop to copy to the terminal's current folder on \(name)" : "Drop to copy to Downloads on \(name)",
                  systemImage: "square.and.arrow.down")
                .font(.title3.bold())
                .padding(14)
                .background(.regularMaterial, in: Capsule())
        }
        .padding(6)
        .allowsHitTesting(false)
    }
}

private struct UploadBanner: View {
    @ObservedObject var session: SessionModel
    var body: some View {
        Group {
            switch session.upload {
            case .sending(let fraction, let what):
                VStack(alignment: .leading, spacing: 6) {
                    Text("Copying \(what)…").font(.callout)
                    ProgressView(value: fraction).frame(width: 280)
                }
                .padding(12)
                .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 10))
            case .done(let m):
                Label(m, systemImage: "checkmark.circle.fill")
                    .padding(12)
                    .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 10))
            case .failed(let m):
                HStack(alignment: .top) {
                    Label(m, systemImage: "exclamationmark.triangle.fill").foregroundStyle(.orange)
                    Button { session.upload = nil } label: { Image(systemName: "xmark") }.buttonStyle(.borderless)
                }
                .padding(12)
                .frame(maxWidth: 520)
                .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 10))
            case nil:
                EmptyView()
            }
        }
        .padding(.bottom, session.upload == nil ? 0 : 24)
    }
}

/// "mainframe wants to open github.com/login/device": a program in the terminal
/// ran `$BROWSER <url>`. Opened only when asked, so nothing printed in a terminal can
/// open pages by itself.
private struct LinkRequestBanner: View {
    @ObservedObject var session: SessionModel
    @Environment(\.openURL) private var openURL
    var body: some View {
        if let url = session.linkRequest {
            HStack(spacing: 12) {
                Image(systemName: "safari").font(.title2).foregroundStyle(.tint)
                VStack(alignment: .leading, spacing: 2) {
                    Text("\(session.host.name.isEmpty ? session.host.address : session.host.name) wants to open a link")
                        .font(.callout.bold())
                    Text(url.absoluteString).font(.callout).foregroundStyle(.secondary)
                        .lineLimit(2).truncationMode(.middle).textSelection(.enabled)
                }
                Spacer(minLength: 0)
                Button("Open") {
                    openURL(url)
                    session.linkRequest = nil
                }
                .buttonStyle(.borderedProminent)
                Button { session.linkRequest = nil } label: { Image(systemName: "xmark") }
                    .buttonStyle(.borderless)
                    .help("Dismiss")
            }
            .padding(12)
            .frame(maxWidth: 560)
            .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 10))
            .padding(.bottom, 24)
            .padding(.horizontal, 12)
        }
    }
}

private struct UploadLoginSheet: View {
    @ObservedObject var session: SessionModel
    let pending: SessionModel.UploadLogin
    @State private var user = ""
    @State private var password = ""
    @State private var remember = true

    var body: some View {
        Form {
            Section {
                TextField("User", text: $user).autocorrectionDisabled()
                    #if os(iOS)
                    .textInputAutocapitalization(.never)
                    #endif
                SecureField("Password", text: $password)
                Toggle("Remember in Keychain", isOn: $remember)
            } header: {
                Text("Log in to \(session.host.address) over SSH to copy files there")
            } footer: {
                if let e = pending.error { Text(e).foregroundStyle(.red) }
                else { Text("Files go to the Downloads folder of this account.") }
            }
            HStack {
                Button("Cancel", role: .cancel) { session.cancelUploadLogin() }
                Spacer()
                Button("Copy Files") { session.uploadLogin(pending, user: user, password: password, remember: remember) }
                    .keyboardShortcut(.defaultAction)
                    .disabled(user.isEmpty || password.isEmpty)
            }
        }
        .formStyle(.grouped)
        .frame(minWidth: 420)
        .onAppear { user = session.host.sshUser.isEmpty ? session.host.desktopUser : session.host.sshUser }
    }
}

/// Special keys for the remote system, in a bar at the side like Sidecar's.
private struct SideKeys: View {
    let controller: DesktopController
    @ObservedObject var session: SessionModel
    var immersive = false
    var onShowControls: (() -> Void)? = nil

    var body: some View {
        #if os(iOS)
        ViewThatFits(in: .vertical) {
            keys.fixedSize()
            ScrollView { keys }.scrollIndicators(.hidden).frame(width: 64)
        }
        .frame(maxHeight: .infinity)
        #else
        keys.frame(maxHeight: .infinity)
        #endif
    }

    private var keys: some View {
        VStack(spacing: 6) {
            #if os(iOS)
            if immersive, let onShowControls {
                key("Show Controls", "arrow.down.right.and.arrow.up.left", action: onShowControls)
            }
            key(session.adjustingZoom ? "Resume Control" : "Zoom Desktop",
                session.adjustingZoom ? "hand.tap" : "plus.magnifyingglass") { session.adjustingZoom.toggle() }
            key("Keyboard", "keyboard") { toggleKeyboard(controller) }
            Divider().frame(width: 28)
            #endif
            switch session.capabilities?.remoteOs ?? session.remoteOs {
            case .mac:
                key("Mission Control", "rectangle.3.group") { controller.chord([Hid.ctrl, Hid.up]) }
                key(session.appsTitle, "square.grid.3x3") { session.openApps(controller) }
                key("Show Desktop", "menubar.dock.rectangle") { controller.chord([Hid.f11]) }
                Divider().frame(width: 28)
                key("Previous Space", "arrow.left") { controller.chord([Hid.ctrl, Hid.left]) }
                key("Next Space", "arrow.right") { controller.chord([Hid.ctrl, Hid.right]) }
                if !session.displays.isEmpty {
                    Divider().frame(width: 28)
                    key("Next Display (Command-Option-Right Arrow)", "display.2") { session.switchDisplay(1) }
                }
            case .linux:
                key("Activities", "square.on.square") { controller.chord([Hid.superKey]) }
                // GNOME's "shift overview up" (Super+Alt+Up), twice: desktop, overview, app
                // grid. Some layouts make one Alt key AltGr instead, so both are sent.
                key("Show Applications", "square.grid.3x3") {
                    let up = {
                        controller.chord([Hid.superKey, Hid.leftAlt, Hid.up])
                        controller.chord([Hid.superKey, Hid.rightAlt, Hid.up])
                    }
                    up()
                    DispatchQueue.main.asyncAfter(deadline: .now() + 0.3) { up() }
                }
                Divider().frame(width: 28)
                key("Previous Workspace", "arrow.left") { controller.chord([Hid.superKey, Hid.pageUp]) }
                key("Next Workspace", "arrow.right") { controller.chord([Hid.superKey, Hid.pageDown]) }
            }
        }
        .padding(.vertical, 10)
        .padding(.horizontal, 6)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 14))
        .padding(6)
    }

    private func key(_ title: String, _ icon: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: icon)
                .font(.system(size: 18, weight: .medium))
                .frame(width: 40, height: 40)
                .contentShape(Rectangle())
        }
        .buttonStyle(.borderless)
        .help(title)
        .accessibilityLabel(title)
    }
}

/// When the app's bars and tabs should step aside for a desktop (iOS full screen).
struct HidesAppChrome: PreferenceKey {
    static let defaultValue = false
    static func reduce(value: inout Bool, nextValue: () -> Bool) { value = value || nextValue() }
}

#if os(iOS)
/// Shows the on-screen keyboard for the desktop, or puts it away.
@MainActor func toggleKeyboard(_ c: DesktopController) {
    guard let v = c.view else { return }
    _ = v.isFirstResponder ? v.resignFirstResponder() : v.becomeFirstResponder()
}
#endif

/// USB HID usages for the special keys.
enum Hid {
    static let ctrl: UInt16 = 0xE0
    static let superKey: UInt16 = 0xE3
    static let up: UInt16 = 0x52
    static let left: UInt16 = 0x50
    static let right: UInt16 = 0x4F
    static let pageUp: UInt16 = 0x4B
    static let pageDown: UInt16 = 0x4E
    static let f11: UInt16 = 0x44
    static let leftAlt: UInt16 = 0xE2
    static let rightAlt: UInt16 = 0xE6
    static let space: UInt16 = 0x2C
    static let enter: UInt16 = 0x28
}

/// A small picture of a Mac's display layout for the Displays menu: the displays
/// that `lit` picks in the accent colour, the others grey. `spread`: drawn apart
/// (Separate Windows).
func displayLayoutIcon(_ displays: [RemoteDisplay], spread: Bool = false, lit: (RemoteDisplay) -> Bool) -> Image {
    let size = CGSize(width: 30, height: 14)
    let rects: [(CGRect, Bool)] = displays.map { d in
        let s = d.scale >= 1 ? d.scale : 1
        return (CGRect(x: Double(d.x), y: Double(d.y), width: Double(d.width) / s, height: Double(d.height) / s), lit(d))
    }
    let box = rects.reduce(CGRect.null) { $0.union($1.0) }
    let k = box.isNull ? 1 : min(size.width / box.width, size.height / box.height)
    let offset = CGPoint(x: (size.width - box.width * k) / 2, y: (size.height - box.height * k) / 2)
    func place(_ r: CGRect) -> CGRect {
        var p = CGRect(x: offset.x + (r.minX - box.minX) * k, y: offset.y + (r.minY - box.minY) * k, width: r.width * k, height: r.height * k)
        p = p.insetBy(dx: 0.75, dy: 0.75)
        if spread { p = p.insetBy(dx: p.width * 0.12, dy: p.height * 0.12) }
        return p
    }
    #if os(macOS)
    let image = NSImage(size: size, flipped: true) { _ in
        for (r, on) in rects {
            (on ? NSColor.controlAccentColor : NSColor.systemGray).setFill()
            NSBezierPath(roundedRect: place(r), xRadius: 1.5, yRadius: 1.5).fill()
        }
        return true
    }
    image.isTemplate = false
    return Image(nsImage: image)
    #else
    let image = UIGraphicsImageRenderer(size: size).image { _ in
        for (r, on) in rects {
            (on ? UIColor.tintColor : UIColor.systemGray).setFill()
            UIBezierPath(roundedRect: place(r), cornerRadius: 1.5).fill()
        }
    }
    return Image(uiImage: image).renderingMode(.original)
    #endif
}
