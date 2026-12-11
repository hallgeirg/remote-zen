import SwiftUI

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

    /// Files dropped on the desktop, copied to ~/Downloads on the host over SSH.
    enum Upload: Equatable {
        case sending(fraction: Double, what: String)
        case done(String)
        case failed(String)
    }
    @Published var upload: Upload?
    /// A file drag is over the desktop.
    @Published var dropTargeted = false
    /// Dropped files waiting for the SSH login (asked in a sheet).
    @Published var uploadNeedsLogin: UploadLogin?
    /// Something that needs the host's SSH login first: copying files, or opening Launchpad.
    struct UploadLogin: Identifiable {
        let id = UUID()
        var urls: [URL] = []
        var temporary = false
        var launchpad = false
        let error: String?
    }

    // MARK: special keys

    enum RemoteOS { case mac, linux }
    /// Which special keys to offer: GNOME for RDP and Linux VNC, macOS for Macs.
    var remoteOS: RemoteOS {
        if host.desktop == .rdp { return .linux }
        if let p = model.peers.first(where: { $0.matches(host) }) { return p.os.lowercased().contains("mac") ? .mac : .linux }
        return host.desktopUser.isEmpty ? .linux : .mac
    }
    /// The Mac's major macOS version, once read over SSH (Launchpad is gone from macOS 26).
    @Published var macMajor: Int?
    var showsLaunchpad: Bool { remoteOS == .mac && host.sshEnabled && (macMajor ?? 0) <= 15 }

    /// Reads the Mac's macOS version when its SSH login is saved.
    func readMacVersion() {
        guard remoteOS == .mac, host.sshEnabled, !host.sshUser.isEmpty, let pw = Keychain.get(host.id + ".ssh") else { return }
        let (core, host) = (self.core, self.host)
        Task {
            let out = try? await Task.detached { try core.sshCommand(host: host, sshPassword: pw, command: "sw_vers -productMajorVersion") }.value
            if let v = out.flatMap({ Int($0.trimmingCharacters(in: .whitespacesAndNewlines)) }) { macMajor = v }
        }
    }

    /// Launchpad has no default shortcut, so it's opened over SSH.
    func launchpad() {
        guard !host.sshUser.isEmpty, let pw = Keychain.get(host.id + ".ssh") else {
            uploadNeedsLogin = UploadLogin(launchpad: true, error: nil)
            return
        }
        openLaunchpad(password: pw, remember: false)
    }

    private func openLaunchpad(password: String, remember: Bool) {
        let (core, host) = (self.core, self.host)
        Task {
            do {
                _ = try await Task.detached { try core.sshCommand(host: host, sshPassword: password, command: "open -a Launchpad") }.value
                if remember { Keychain.set(password, for: host.id + ".ssh") }
                if macMajor == nil { readMacVersion() }
            } catch CoreError.AuthFailed(let m) {
                Keychain.delete(host.id + ".ssh")
                uploadNeedsLogin = UploadLogin(launchpad: true, error: m)
            } catch {
                upload = .failed("Couldn't open Launchpad: \(error)")
            }
        }
    }
    var host: Host
    let kind: SessionKind
    private let core: Core
    private let model: AppModel
    private var typedPassword: String?
    private var remember = true

    init(host: Host, kind: SessionKind, model: AppModel) {
        self.host = host
        self.kind = kind
        self.model = model
        core = model.core
    }

    var keychainKey: String { host.id + (kind == .terminal ? ".ssh" : ".desktop") }
    var user: String {
        get { kind == .terminal ? host.sshUser : host.desktopUser }
        set { if kind == .terminal { host.sshUser = newValue } else { host.desktopUser = newValue } }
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
            self.user = user
            model.save(host)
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
        phase = .connecting
        let (core, host, kind) = (self.core, self.host, self.kind)
        Task {
            do {
                switch kind {
                case .terminal:
                    let c = TerminalController()
                    c.onClosed = { [weak self] r in self?.phase = .ended(r) }
                    let s = try await Task.detached {
                        try core.openTerminal(host: host, password: password, privateKey: nil, cols: 100, rows: 30, view: c)
                    }.value
                    c.session = s
                    phase = .terminal(c)
                case .desktop:
                    let c = DesktopController()
                    c.onClosed = { [weak self] r in
                        guard let self else { return }
                        // GNOME won't share a locked screen; unlocking needs the SSH login.
                        if let r, r.contains("refused to share its screen"), self.host.sshEnabled {
                            self.phase = .needsUnlock(nil)
                        } else {
                            self.phase = .ended(r)
                        }
                    }
                    // The SSH login (if saved) lets the core unlock a locked Linux
                    // desktop before RDP; GNOME won't share a locked screen.
                    let sshPassword = host.sshEnabled ? Keychain.get(host.id + ".ssh") : nil
                    let s = try await Task.detached {
                        try core.openDesktop(host: host, password: password, sshPassword: sshPassword, width: 1920, height: 1080, view: c)
                    }.value
                    c.session = s
                    c.commandIsControl = remoteOS == .linux
                    c.startClipboardSync()
                    c.onDropTargeted = { [weak self] t in self?.dropTargeted = t }
                    c.onDropFiles = { [weak self] urls, temporary in self?.upload(urls, temporary: temporary) }
                    readMacVersion()
                    phase = .desktop(c)
                }
                if let pw = typedPassword, remember { Keychain.set(pw, for: keychainKey) }
            } catch let e as CoreError {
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
                phase = .failed("\(error)")
            }
        }
    }

    /// Unlocks the screen over SSH, then connects the desktop again.
    func unlockAndConnect(user: String, password: String, remember: Bool) {
        if user != host.sshUser {
            host.sshUser = user
            model.save(host)
        }
        phase = .connecting
        let (core, host) = (self.core, self.host)
        Task {
            do {
                try await Task.detached { try core.unlockDesktop(host: host, sshPassword: password) }.value
                if remember { Keychain.set(password, for: host.id + ".ssh") }
                connect(password: typedPassword ?? Keychain.get(keychainKey))
            } catch CoreError.AuthFailed(let m) {
                phase = .needsUnlock(m)
            } catch CoreError.Connection(let m) {
                phase = .needsUnlock(m)
            } catch {
                phase = .needsUnlock("\(error)")
            }
        }
    }

    // MARK: uploads

    func upload(_ urls: [URL], temporary: Bool) {
        if case .sending = upload { return } // one batch at a time
        guard host.sshEnabled else {
            upload = .failed("Uploading files uses SSH. Turn on Terminal (SSH) for this host with Edit Host…, and Remote Login on the machine.")
            if temporary { discard(urls) }
            return
        }
        guard !host.sshUser.isEmpty, let pw = Keychain.get(host.id + ".ssh") else {
            uploadNeedsLogin = UploadLogin(urls: urls, temporary: temporary, error: nil)
            return
        }
        send(urls, temporary: temporary, password: pw, remember: false)
    }

    func uploadLogin(_ pending: UploadLogin, user: String, password: String, remember: Bool) {
        uploadNeedsLogin = nil
        if user != host.sshUser {
            host.sshUser = user
            model.save(host)
        }
        if pending.launchpad {
            openLaunchpad(password: password, remember: remember)
        } else {
            send(pending.urls, temporary: pending.temporary, password: password, remember: remember)
        }
    }

    func cancelUploadLogin() {
        if let p = uploadNeedsLogin, p.temporary { discard(p.urls) }
        uploadNeedsLogin = nil
    }

    private func send(_ urls: [URL], temporary: Bool, password: String, remember: Bool) {
        let what = urls.count == 1 ? urls[0].lastPathComponent : "\(urls.count) items"
        upload = .sending(fraction: 0, what: what)
        let reporter = UploadReporter { [weak self] sent, total in
            Task { @MainActor in
                guard let self, case .sending = self.upload else { return }
                self.upload = .sending(fraction: total > 0 ? Double(sent) / Double(total) : 0, what: what)
            }
        }
        let (core, host) = (self.core, self.host)
        let scoped = urls.map { $0.startAccessingSecurityScopedResource() }
        Task {
            var retrying = false
            defer {
                for (u, s) in zip(urls, scoped) where s { u.stopAccessingSecurityScopedResource() }
                if temporary && !retrying { discard(urls) }
            }
            do {
                _ = try await Task.detached {
                    try core.uploadFiles(host: host, sshPassword: password, paths: urls.map(\.path), progress: reporter)
                }.value
                if remember { Keychain.set(password, for: host.id + ".ssh") }
                upload = .done("\(what) copied to Downloads on \(host.name.isEmpty ? host.address : host.name)")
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
        switch phase {
        case .terminal(let c): c.session?.close()
        case .desktop(let c): c.stopClipboardSync(); c.session?.close()
        default: break
        }
    }
}

struct SessionScreen: View {
    @ObservedObject var session: SessionModel
    /// Shown and focused (other open sessions stay connected in the background).
    let active: Bool
    let onClose: () -> Void

    var body: some View {
        SessionBody(session: session, active: active, onClose: onClose)
    }
}

private struct SessionBody: View {
    @ObservedObject var session: SessionModel
    let active: Bool
    let onClose: () -> Void
    @AppStorage("showSideKeys") private var showSideKeys = true
    @State private var user = ""
    @State private var password = ""
    @State private var remember = true
    #if os(iOS)
    @State private var keyboardShown = false
    #endif

    var body: some View {
        content
            .toolbar {
                if active {
                    if case .desktop = session.phase {
                        ToolbarItem {
                            Button { showSideKeys.toggle() } label: { Label(showSideKeys ? "Hide Special Keys" : "Show Special Keys", systemImage: "sidebar.left") }
                                .help(showSideKeys ? "Hide the special keys bar" : "Show the special keys bar")
                        }
                    }
                    ToolbarItem {
                        Button { onClose() } label: { Label("Disconnect", systemImage: "xmark.circle") }
                    }
                    #if os(iOS)
                    if case .desktop(let c) = session.phase {
                        ToolbarItem {
                            Button {
                                keyboardShown.toggle()
                                _ = keyboardShown ? c.view?.becomeFirstResponder() : c.view?.resignFirstResponder()
                            } label: { Label("Keyboard", systemImage: "keyboard") }
                        }
                    }
                    #endif
                }
            }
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
                            "Log in to \(session.host.address) (your Mac account, or leave User empty for a VNC password)")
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
            ContentUnavailableView {
                Label("Couldn't connect", systemImage: "bolt.horizontal.circle")
            } description: { Text(m) } actions: {
                Button("Try Again") { session.start() }
            }
        case .ended(let reason):
            ContentUnavailableView {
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
        case .desktop(let c):
            HStack(spacing: 0) {
                if showSideKeys { SideKeys(controller: c, session: session) }
                DesktopHostView(controller: c, active: active)
            }
                .ignoresSafeArea(edges: .bottom)
                .overlay { if session.dropTargeted { DropHint(host: session.host) } }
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
    let host: Host
    var body: some View {
        ZStack {
            RoundedRectangle(cornerRadius: 12)
                .strokeBorder(Color.accentColor, style: StrokeStyle(lineWidth: 4, dash: [10, 6]))
                .background(Color.accentColor.opacity(0.12))
            Label("Drop to copy to Downloads on \(host.name.isEmpty ? host.address : host.name)", systemImage: "square.and.arrow.down")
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
        .padding(.bottom, 24)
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
                Text(pending.launchpad ? "Log in to \(session.host.address) over SSH to open Launchpad" : "Log in to \(session.host.address) over SSH to copy files there")
            } footer: {
                if let e = pending.error { Text(e).foregroundStyle(.red) }
                else if pending.launchpad { Text("Launchpad has no keyboard shortcut, so Remote Zen opens it over SSH (Remote Login).") }
                else { Text("Files go to the Downloads folder of this account.") }
            }
            HStack {
                Button("Cancel", role: .cancel) { session.cancelUploadLogin() }
                Spacer()
                Button(pending.launchpad ? "Open Launchpad" : "Copy Files") { session.uploadLogin(pending, user: user, password: password, remember: remember) }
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

    var body: some View {
        VStack(spacing: 6) {
            switch session.remoteOS {
            case .mac:
                key("Mission Control", "rectangle.3.group") { controller.chord([Hid.ctrl, Hid.up]) }
                if session.showsLaunchpad { key("Launchpad", "square.grid.3x3") { session.launchpad() } }
                key("Show Desktop", "menubar.dock.rectangle") { controller.chord([Hid.f11]) }
                Divider().frame(width: 28)
                key("Previous Space", "arrow.left") { controller.chord([Hid.ctrl, Hid.left]) }
                key("Next Space", "arrow.right") { controller.chord([Hid.ctrl, Hid.right]) }
            case .linux:
                key("Activities", "square.on.square") { controller.chord([Hid.superKey]) }
                // Super twice: the overview, then its applications grid.
                key("Show Applications", "square.grid.3x3") {
                    controller.chord([Hid.superKey])
                    DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) { controller.chord([Hid.superKey]) }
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
        .frame(maxHeight: .infinity)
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
}
