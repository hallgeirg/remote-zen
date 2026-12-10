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
    struct UploadLogin: Identifiable {
        let id = UUID()
        let urls: [URL]
        let temporary: Bool
        let error: String?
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
                    c.startClipboardSync()
                    c.onDropTargeted = { [weak self] t in self?.dropTargeted = t }
                    c.onDropFiles = { [weak self] urls, temporary in self?.upload(urls, temporary: temporary) }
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
        send(pending.urls, temporary: pending.temporary, password: password, remember: remember)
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
    let host: Host
    let kind: SessionKind
    let onClose: () -> Void
    @EnvironmentObject var model: AppModel
    @StateObject private var s = Holder()

    /// Builds the SessionModel once, with the environment's AppModel.
    final class Holder: ObservableObject {
        var session: SessionModel?
    }

    var body: some View {
        let session = s.session ?? {
            let m = SessionModel(host: host, kind: kind, model: model)
            s.session = m
            m.start()
            return m
        }()
        SessionBody(session: session, onClose: { session.close(); onClose() })
    }
}

private struct SessionBody: View {
    @ObservedObject var session: SessionModel
    let onClose: () -> Void
    @State private var user = ""
    @State private var password = ""
    @State private var remember = true
    #if os(iOS)
    @State private var keyboardShown = false
    #endif

    var body: some View {
        content
            .toolbar {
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
            TerminalHostView(controller: c)
                #if os(macOS)
                .padding(4)
                #endif
                .background(Color.black)
        case .desktop(let c):
            DesktopHostView(controller: c)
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
