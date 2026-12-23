import SwiftUI
import UniformTypeIdentifiers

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
                    if !session.asksOnlyForCode {
                        TextField("User", text: $user).autocorrectionDisabled()
                            #if os(iOS)
                            .textInputAutocapitalization(.never)
                            #endif
                    }
                    SecureField(session.asksOnlyForCode ? "Access code" : "Password", text: $password)
                    Toggle("Remember in Keychain", isOn: $remember)
                } header: {
                    if session.asksOnlyForCode {
                        Text("Access code for \(session.host.address) (shown by TailRemote on it)")
                    } else {
                        Text(session.kind == .terminal ? "Log in to \(session.host.address) (SSH)" :
                                session.host.desktop == .rdp ? "Log in to \(session.host.address) (RDP)" :
                                session.remoteOs == .mac ? "Log in to \(session.host.address) (your Mac account, or leave User empty for a VNC password)" :
                                "Log in to \(session.host.address) (your account on it, or leave User empty for a VNC password)")
                    }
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
            .onAppear {
                user = session.user.isEmpty && !session.asksOnlyForCode ? (session.kind == .terminal ? session.host.desktopUser : session.host.sshUser) : session.user
            }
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
