import SwiftUI

@main
struct RemoteZenApp: App {
    @StateObject private var model = AppModel()
    @Environment(\.scenePhase) private var phase

    var body: some Scene {
        WindowGroup {
            ContentView()
                .environmentObject(model)
        }
        .commands { SessionCommands(model: model) }
        // Certificates pinned during sessions are kept too (see DataBackup).
        // The older form of onChange: macOS 13 has no other for scenes.
        .onChange(of: phase) { p in
            if p != .active { model.backUp() }
            else { model.refreshDesktopLogins(force: true) }
        }
        #if os(macOS)
        .defaultSize(width: 1100, height: 720)
        #endif

        // A session moved out of the main window ("Open in New Window").
        WindowGroup("Session", id: "session", for: String.self) { $id in
            DetachedSession(id: id)
                .environmentObject(model)
        }
        #if os(macOS)
        .defaultSize(width: 1280, height: 800)
        #endif
    }
}

/// One session in a window of its own. Closing the window puts the session back
/// into the main window, still connected; Disconnect ends it.
struct DetachedSession: View {
    @EnvironmentObject var model: AppModel
    let id: String?
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            if let id, let s = model.sessions.first(where: { $0.id == id }) {
                SessionScreen(session: s.model, active: true, onAttach: { dismiss() }) {
                    model.closeSession(s)
                    dismiss()
                }
                .navigationTitle(s.title)
                #if os(iOS)
                .navigationBarTitleDisplayMode(.inline)
                #endif
                .onAppear { model.detached.insert(id) }
                .onDisappear { model.detached.remove(id) }
            } else {
                // The session ended (or the window was restored after a restart).
                Color.clear.onAppear { dismiss() }
            }
        }
    }
}

enum SessionKind: String, Hashable {
    case terminal, desktop
}

struct ContentView: View {
    @EnvironmentObject var model: AppModel
    /// Kept in the model, so the Session menu (Cmd+1…9, Cmd+Shift+[ ]) can switch tabs.
    private var selection: String? {
        get { model.selection }
        nonmutating set { model.selection = newValue }
    }
    @State private var editing: Host?
    @State private var renaming: OpenSession?
    @State private var newName = ""
    @Environment(\.openWindow) private var openWindow
    @Environment(\.supportsMultipleWindows) private var multipleWindows
    /// A desktop is shown full screen (iOS): no navigation bar, tabs or sidebar.
    @State private var hideChrome = false
    @State private var columns: NavigationSplitViewVisibility = .automatic

    /// Devices on the person's own Tailscale account, shown in "My devices".
    private var myPeers: [TailnetPeer] { model.tailnet.state == "Running" ? model.peers.filter(\.mine) : [] }
    /// Saved hosts that aren't one of those devices.
    private var otherHosts: [Host] {
        model.hosts.filter { h in !myPeers.contains { $0.matches(h) } && !model.hiddenPeers.contains { $0.matches(h) } }
    }

    var body: some View {
        NavigationSplitView(columnVisibility: $columns) {
            List(selection: $model.selection) {
                Section("Hosts") {
                    if otherHosts.isEmpty {
                        Text(model.tailnet.state == "Running" ? "Add other machines with +." : "No hosts yet. Add one with +, or connect to Tailscale below.")
                            .font(.callout).foregroundStyle(.secondary)
                    }
                    ForEach(otherHosts) { h in
                        NavigationLink(value: h.id) { HostRow(host: h) }
                            .contextMenu {
                                Button("Edit…") { editing = h }
                                Button("Delete", role: .destructive) { model.delete(h) }
                            }
                    }
                }
                TailnetSection(peers: myPeers, onAdded: { h in selection = h.id; editing = h }, onEdit: { editing = $0 })
            }
            .navigationTitle("Mobilzoom")
            .toolbar {
                ToolbarItem {
                    Menu {
                        Button("New Host…") { editing = newBlankHost() }
                        Button("Add Test Screen") { model.addTestScreen() }
                    } label: { Label("Add", systemImage: "plus") }
                }
            }
            #if os(macOS)
            .navigationSplitViewColumnWidth(min: 240, ideal: 280)
            #endif
        } detail: {
            VStack(spacing: 0) {
                if !model.sessions.isEmpty && !hideChrome {
                    SessionTabs(
                        onRename: { s in newName = s.title; renaming = s },
                        onDetach: multipleWindows ? { s in detach(s) } : nil,
                        onShowWindow: { s in openWindow(id: "session", value: s.id) },
                        onClose: { s in close(s) })
                    Divider()
                }
                detail
            }
            // Tabs at the top, always: a session view that wants more room than the
            // window has (a desktop picture) mustn't push the stack off-centre.
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
            #if os(iOS)
            .onPreferenceChange(HidesAppChrome.self) { hide in
                guard hide != hideChrome else { return }
                hideChrome = hide
                columns = hide ? .detailOnly : .automatic
            }
            .toolbar(hideChrome ? .hidden : .visible, for: .navigationBar)
            .statusBarHidden(hideChrome)
            .persistentSystemOverlays(hideChrome ? .hidden : .automatic)
            #endif
        }
        #if DEBUG
        // RZ_AUTOTEST=<host id>: open its Desktop, then go back to the host and open a Terminal (crash repro).
        .task {
            // RZ_AUTOTEST=testscreen: the built-in test screen (no saved hosts needed).
            guard let id = ProcessInfo.processInfo.environment["RZ_AUTOTEST"] else { return }
            #if targetEnvironment(simulator)
            // Blank username stops at the login form. No credentials or real network needed.
            if id == "ssh-login-form" {
                var host = newBlankHost()
                host.name = "Login fixture"
                host.address = "login.example.invalid"
                host.tailnet = true
                model.hosts = [host]
                let ts = ProcessInfo.processInfo.environment["RZ_AUTOTEST_KIND"] == "tailscale"
                model.peers = [TailnetPeer(nodeId: "fixture", tailscaleSsh: ts, name: host.name,
                                           dnsName: host.address, os: "linux", online: true,
                                           ip: nil, mine: true, owner: "Fixture")]
                selection = host.id
                return
            }
            #endif
            if id == "testscreen" { model.addTestScreen() }
            guard let h = model.hosts.first(where: { id == "testscreen" ? $0.address == "127.0.0.1" : $0.id == id }) else { return }
            func log(_ m: String) { print("AUTOTEST", m); fflush(stdout) }
            try? await Task.sleep(for: .seconds(1))
            selection = h.id
            try? await Task.sleep(for: .seconds(1))
            #if os(macOS)
            // RZ_AUTOTEST_KIND=tabs: open two sessions, then click along the tab row.
            if ProcessInfo.processInfo.environment["RZ_AUTOTEST_KIND"] == "tabs" {
                // With RZ_AUTOTEST_DESKTOP=1 the first tab is a connected desktop (the built-in test screen).
                var a = model.openSession(h, .terminal)
                if ProcessInfo.processInfo.environment["RZ_AUTOTEST_DESKTOP"] != nil {
                    model.closeSession(a)
                    model.addTestScreen()
                    if let t = model.hosts.first(where: { $0.address == "127.0.0.1" }) { a = model.openSession(t, .desktop) }
                    selection = a.id
                    try? await Task.sleep(for: .seconds(3))
                    log("desktop phase: \(a.model.phase)")
                }
                let b = model.openSession(h, .terminal)
                selection = b.id
                try? await Task.sleep(for: .seconds(3))
                guard let w = NSApp.windows.first(where: { $0.isVisible && $0.contentView != nil }) else { exit(1) }
                let y = w.contentLayoutRect.maxY - 19
                log("window \(w.frame) layout \(w.contentLayoutRect)")
                if let wait = ProcessInfo.processInfo.environment["RZ_AUTOTEST_WAIT"].flatMap(Double.init) {
                    // Real clicks from outside: report the selection every half second.
                    NSApp.activate(ignoringOtherApps: true); w.makeKeyAndOrderFront(nil)
                    let screenH = NSScreen.screens[0].frame.height
                    log("tab row at screen y(top-left)=\(Int(screenH - (w.frame.minY + y))) x from \(Int(w.frame.minX))")
                    let end = Date().addingTimeInterval(wait)
                    var last = ""
                    while Date() < end {
                        let now = selection == a.id ? "tab 1" : selection == b.id ? "tab 2" : "other"
                        if now != last { log("selection \(now) sessions=\(model.sessions.count)"); last = now }
                        try? await Task.sleep(for: .milliseconds(200))
                    }
                    exit(0)
                }
                for x in stride(from: 300.0, through: 820.0, by: 40.0) {
                    selection = h.id
                    for t in [NSEvent.EventType.leftMouseDown, .leftMouseUp] {
                        let e = NSEvent.mouseEvent(with: t, location: NSPoint(x: x, y: y), modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: w.windowNumber, context: nil, eventNumber: 0, clickCount: 1, pressure: 1)!
                        w.sendEvent(e)
                        try? await Task.sleep(for: .milliseconds(300))
                    }
                    try? await Task.sleep(for: .milliseconds(400))
                    let hit = w.contentView?.hitTest(w.contentView!.superview!.convert(NSPoint(x: x, y: y), from: nil))
                    log("x=\(Int(x)) -> \(selection == a.id ? "tab 1" : selection == b.id ? "tab 2" : "nothing") sessions=\(model.sessions.count) hit=\(hit.map { String(describing: type(of: $0)) } ?? "nil")")
                }
                exit(0)
            }
            // RZ_AUTOTEST_KIND=tabdrag: drag the first tab onto the second.
            if ProcessInfo.processInfo.environment["RZ_AUTOTEST_KIND"] == "tabdrag" {
                let a = model.openSession(h, .terminal), b = model.openSession(h, .terminal)
                selection = b.id
                try? await Task.sleep(for: .seconds(3))
                guard let w = NSApp.windows.first(where: { $0.isVisible && $0.contentView != nil }) else { exit(1) }
                let y = w.contentLayoutRect.maxY - 19
                func send(_ t: NSEvent.EventType, _ x: CGFloat) async {
                    w.sendEvent(NSEvent.mouseEvent(with: t, location: NSPoint(x: x, y: y), modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: w.windowNumber, context: nil, eventNumber: 0, clickCount: 1, pressure: 1)!)
                    try? await Task.sleep(for: .milliseconds(30))
                }
                await send(.leftMouseDown, 340)
                for x in stride(from: 345.0, through: 600.0, by: 5.0) { await send(.leftMouseDragged, x) }
                await send(.leftMouseUp, 600)
                try? await Task.sleep(for: .seconds(1))
                log("order: " + model.sessions.map { $0.id == a.id ? "1" : $0.id == b.id ? "2" : "?" }.joined(separator: ","))
                exit(0)
            }
            #endif
            // RZ_AUTOTEST_KIND=desktop: only open the Desktop and leave it up for 40 s (to look at).
            if ProcessInfo.processInfo.environment["RZ_AUTOTEST_KIND"] == "desktop" {
                let s = model.openSession(h, .desktop)
                selection = s.id; log("desktop opened")
                try? await Task.sleep(for: .seconds(40))
                log("done: desktop=\(s.model.phase)")
                exit(0)
            }
            // RZ_AUTOTEST_KIND=terminal: only open a Terminal and watch it for a while.
            if ProcessInfo.processInfo.environment["RZ_AUTOTEST_KIND"] == "terminal" {
                let s = model.openSession(h, .terminal)
                selection = s.id; log("terminal opened")
                try? await Task.sleep(for: .seconds(8))
                if case .terminal = s.model.phase { log("done: terminal=connected") } else { log("done: terminal=\(s.model.phase)") }
                exit(0)
            }
            selection = model.openSession(h, .desktop).id; log("desktop opened")
            try? await Task.sleep(for: .seconds(8))
            selection = h.id; log("back to host")
            try? await Task.sleep(for: .seconds(1))
            selection = model.openSession(h, .terminal).id; log("terminal opened")
            try? await Task.sleep(for: .seconds(6))
            selection = model.sessions.first?.id; log("desktop shown again")
            try? await Task.sleep(for: .seconds(3))
            log("done: " + model.sessions.map { s in
                switch s.model.phase {
                case .terminal: "\(s.title)=connected"
                case .desktop: "\(s.title)=connected"
                case .failed(let m), .ended(.some(let m)): "\(s.title)=\(m)"
                default: "\(s.title)=other"
                }
            }.joined(separator: ", "))
            exit(0)
        }
        #endif
        // Picking a detached session in the sidebar brings its window to the front.
        .onChangeOf(selection) { id in
            if let id, model.detached.contains(id) { openWindow(id: "session", value: id) }
        }
        .alert("Rename Session", isPresented: Binding(get: { renaming != nil }, set: { if !$0 { renaming = nil } })) {
            TextField("Name", text: $newName)
            Button("Rename") {
                if let s = renaming { model.rename(s, to: newName) }
                renaming = nil
            }
            Button("Cancel", role: .cancel) { renaming = nil }
        } message: {
            Text("Leave it empty for the automatic name.")
        }
        .sheet(item: $editing) { h in
            HostEditor(host: h) { saved in model.save(saved); selection = saved.id; editing = nil } onCancel: { editing = nil }
        }
        .alert("Something went wrong", isPresented: Binding(get: { model.errorMessage != nil }, set: { if !$0 { model.errorMessage = nil } })) {
            Button("OK") { model.errorMessage = nil }
        } message: { Text(model.errorMessage ?? "") }
    }
}

extension ContentView {
    /// The selected session (every open session stays alive; only this one is shown),
    /// or the selected host, or a hint.
    private var detail: some View {
        ZStack {
            // Every open session stays alive; only the selected one is shown.
            ForEach(model.sessions.filter { !model.detached.contains($0.id) }) { s in
                SessionScreen(session: s.model, active: selection == s.id,
                              onDetach: multipleWindows ? { detach(s) } : nil) { close(s) }
                    .frame(minWidth: 0, maxWidth: .infinity, minHeight: 0, maxHeight: .infinity)
                    .modifier(ClipKeepingEdges())
                    .opacity(selection == s.id ? 1 : 0)
                    .allowsHitTesting(selection == s.id)
            }
            if let s = model.sessions.first(where: { $0.id == selection }) {
                if model.detached.contains(s.id) {
                    EmptyState {
                        Label("\(s.title) is in its own window", systemImage: "macwindow")
                    } actions: {
                        Button("Show Window") { openWindow(id: "session", value: s.id) }
                    }
                    .navigationTitle(s.title)
                } else {
                    Color.clear.frame(width: 0, height: 0).navigationTitle(s.title)
                }
            } else if let id = selection, let h = model.hosts.first(where: { $0.id == id })
                ?? model.peers.first(where: { $0.dnsName == id }).flatMap(model.host(for:)) {
                HostDetail(host: h, onEdit: { editing = h }, onOpen: { kind in
                    selection = model.openSession(h, kind).id
                })
                .id(h.id)
            } else {
                EmptyState("Pick a host", systemImage: "desktopcomputer",
                                       description: Text("Each host has two ways in: Terminal and Desktop."))
            }
        }
        .frame(minWidth: 0, maxWidth: .infinity, minHeight: 0, maxHeight: .infinity)
        .modifier(ClipKeepingEdges())
    }

    fileprivate func detach(_ s: OpenSession) {
        if selection == s.id { selection = neighbour(of: s) }
        openWindow(id: "session", value: s.id)
    }

    fileprivate func close(_ s: OpenSession) {
        if selection == s.id { selection = neighbour(of: s) }
        model.closeSession(s)
    }

    /// What to show when a tab goes away: the tab after it (or before it), skipping
    /// sessions in windows of their own; with no tab left, its host.
    private func neighbour(of s: OpenSession) -> String {
        let here = model.sessions.filter { $0.id == s.id || !model.detached.contains($0.id) }
        guard let i = here.firstIndex(where: { $0.id == s.id }) else { return s.hostId }
        if i + 1 < here.count { return here[i + 1].id }
        if i > 0 { return here[i - 1].id }
        return s.hostId
    }
}

struct HostRow: View {
    let host: Host
    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 6) {
                Text(host.name.isEmpty ? host.address : host.name).fontWeight(.medium)
                if host.tailnet { Image(systemName: "network").font(.caption).foregroundStyle(.secondary) }
            }
            ServicesLine(host: host)
        }
    }
}

struct CheckingLine: View {
    var body: some View {
        HStack(spacing: 6) { ProgressView().controlSize(.mini); Text("Checking…") }
            .font(.caption).foregroundStyle(.secondary)
    }
}

struct ServicesLine: View {
    let host: Host
    var body: some View {
        HStack(spacing: 6) {
            if !host.sshEnabled && host.desktop == .none { Text("Nothing to connect to") }
            if host.sshEnabled { Label("Terminal", systemImage: "terminal").labelStyle(.titleAndIcon) }
            switch host.desktop {
            case .vnc: Label("VNC", systemImage: "display")
            case .rdp: Label("RDP", systemImage: "display")
            case .none: EmptyView()
            }
        }
        .font(.caption).foregroundStyle(.secondary)
    }
}

// MARK: - Tailnet

struct TailnetSection: View {
    @EnvironmentObject var model: AppModel
    /// The person's own devices (already filtered by the caller).
    let peers: [TailnetPeer]
    let onAdded: (Host) -> Void
    let onEdit: (Host) -> Void
    @State private var adding: String?
    /// "Shared with me" starts folded; opening it is remembered.
    @AppStorage("sharedWithMeOpen") private var sharedOpen = false

    private var shared: [TailnetPeer] { model.peers.filter { !$0.mine && $0.online } }

    var body: some View {
        switch model.tailnet.state {
        case "Running":
            Section {
                // Identified by the saved host's id: a List row's selection value is its
                // ForEach id, and the detail looks hosts up by id.
                ForEach(peers.filter { p in p.online || model.host(for: p) != nil }, id: \.self) { p in
                    if let h = model.host(for: p) {
                        NavigationLink(value: h.id) {
                            DeviceRow(name: h.name.isEmpty ? p.name : h.name, detail: nil, online: p.online) {
                                if model.checking.contains(p.dnsName) { CheckingLine() } else { ServicesLine(host: h) }
                            }
                        }
                        .tag(h.id)
                        .contextMenu {
                            Button("Edit…") { onEdit(h) }
                            Button("Check Again") { model.checkAgain(h) }
                        }
                    } else {
                        // Being set up right now (it appears as a host in a moment).
                        DeviceRow(name: p.name, detail: nil, online: p.online) { CheckingLine() }
                            .tag(p.dnsName)
                    }
                }
                if !shared.isEmpty {
                    DisclosureGroup(isExpanded: $sharedOpen) {
                        ForEach(shared, id: \.dnsName) { p in
                            HStack {
                                DeviceRow(name: p.name, detail: p.owner.isEmpty ? p.os : "\(p.os) · from \(p.owner)", online: true) { EmptyView() }
                                Spacer()
                                if model.host(for: p) != nil {
                                    Image(systemName: "checkmark").foregroundStyle(.secondary)
                                        .help("Added to Hosts")
                                } else if adding == p.dnsName {
                                    ProgressView().controlSize(.small)
                                } else {
                                    Button("Add") {
                                        adding = p.dnsName
                                        Task { let h = await model.addFromTailnet(p); adding = nil; onAdded(h) }
                                    }
                                    .buttonStyle(.bordered)
                                    .controlSize(.small)
                                    .help("Add \(p.name) to Hosts")
                                }
                            }
                        }
                    } label: {
                        HStack {
                            Text("Shared with me")
                            Spacer()
                            Text("\(shared.count)")
                                .font(.caption.monospacedDigit())
                                .foregroundStyle(.secondary)
                                .padding(.horizontal, 7)
                                .padding(.vertical, 1)
                                .background(Color.secondary.opacity(0.18), in: Capsule())
                        }
                    }
                }
            } header: {
                Text("Tailscale")
            } footer: {
                if let me = model.tailnet.selfName { Text("This device: \(me)") }
            }
        default:
            Section("Tailscale") {
                if model.tailnet.state == "Off" {
                    Button { model.startTailnet() } label: { Label("Connect to Tailscale", systemImage: "network") }
                } else if let url = model.tailnet.authUrl.flatMap(URL.init(string:)) {
                    Button { openURL(url) } label: { Label("Sign in to Tailscale", systemImage: "person.badge.key") }
                } else {
                    HStack { ProgressView().controlSize(.small); Text(model.tailnet.state.isEmpty ? "Starting…" : model.tailnet.state) }
                }
            }
        }
    }
}

struct DeviceRow<Extra: View>: View {
    let name: String
    let detail: String?
    let online: Bool
    @ViewBuilder let extra: () -> Extra
    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 6) {
                Circle().fill(online ? Color.green : Color.secondary.opacity(0.4)).frame(width: 7, height: 7)
                Text(name).fontWeight(.medium)
            }
            if let detail { Text(detail).font(.caption).foregroundStyle(.secondary) }
            extra()
        }
        .opacity(online ? 1 : 0.6)
    }
}

// MARK: - Host detail

struct HostDetail: View {
    @EnvironmentObject var model: AppModel
    let host: Host
    let onEdit: () -> Void
    let onOpen: (SessionKind) -> Void

    var body: some View {
        VStack(spacing: 24) {
            VStack(spacing: 4) {
                Text(host.name.isEmpty ? host.address : host.name).font(.largeTitle.bold())
                Text(host.address + (host.tailnet ? " · via Tailscale" : "")).foregroundStyle(.secondary)
            }
            HStack(spacing: 16) {
                if host.sshEnabled {
                    let method = model.tailscaleSSHNode(for: host) == nil ? "SSH" : "Tailscale SSH"
                    BigButton(title: "Terminal", subtitle: method + (host.sshUser.isEmpty ? "" : " as \(host.sshUser)"), icon: "terminal") { onOpen(.terminal) }
                        .accessibilityIdentifier("Open Terminal")
                }
                if host.desktop != .none {
                    BigButton(title: "Desktop", subtitle: host.desktop == .rdp ? "RDP" : "VNC", icon: "display") { onOpen(.desktop) }
                }
            }
            if host.sshEnabled || host.desktop != .none {
                Text("Each Terminal opens a new session; open sessions are tabs at the top of the window.")
                    .font(.callout).foregroundStyle(.secondary)
            }
            if !host.sshEnabled && host.desktop == .none {
                Text("Nothing answers on \(host.name.isEmpty ? host.address : host.name) yet. Turn on Remote Login (SSH), Screen Sharing (VNC) or Remote Desktop (RDP) there; Mobilzoom checks again every few minutes.")
                    .multilineTextAlignment(.center).foregroundStyle(.secondary).frame(maxWidth: 420)
                if host.tailnet { Button("Check Again") { model.checkAgain(host) } }
            }
            if model.core.usesDesktopSync(host: host) {
                VStack(spacing: 8) {
                    if let notice = model.syncNotice {
                        Text(notice)
                    } else if let sync = model.desktopSync[host.id] {
                        Text(sync.notice)
                        ForEach(sync.choices, id: \.token) { choice in
                            Button("Use login from \(choice.source)") {
                                model.refreshDesktopLogins(hostId: host.id, choice: choice.token)
                            }
                        }
                    } else {
                        Text("Waiting for this computer in Tailscale")
                    }
                    Button("Refresh desktop logins") { model.refreshDesktopLogins(force: true) }
                }
                .font(.callout)
                .disabled(model.syncingLogins)
            }
            Button("Edit Host…", action: onEdit)
        }
        .padding()
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .navigationTitle(host.name.isEmpty ? host.address : host.name)
    }
}

struct BigButton: View {
    let title: String, subtitle: String, icon: String
    let action: () -> Void
    var body: some View {
        let button = Button(action: action) {
            VStack(spacing: 8) {
                Image(systemName: icon).font(.system(size: 34))
                Text(title).font(.headline)
                Text(subtitle).font(.caption).foregroundStyle(.secondary)
            }
            .frame(width: 150, height: 130)
        }
        if #available(macOS 14, *) {
            button.buttonStyle(.bordered)
        } else {
            // macOS 13's bordered button keeps its usual height and cuts the content off.
            button.buttonStyle(TileButtonStyle())
        }
    }
}

/// A tall button: the content on a rounded grey tile, darker while pressed.
private struct TileButtonStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .background(RoundedRectangle(cornerRadius: 8).fill(Color.primary.opacity(configuration.isPressed ? 0.16 : 0.07)))
            .contentShape(RoundedRectangle(cornerRadius: 8))
    }
}

// MARK: - Host editor

struct HostEditor: View {
    @State var host: Host
    let onSave: (Host) -> Void
    let onCancel: () -> Void

    var body: some View {
        NavigationStack {
            Form {
                Section("Host") {
                    TextField("Name", text: $host.name)
                    TextField("Address (name or IP)", text: $host.address)
                        .autocorrectionDisabled()
                        #if os(iOS)
                        .textInputAutocapitalization(.never).keyboardType(.URL)
                        #endif
                    Toggle("On my tailnet", isOn: $host.tailnet)
                }
                Section("Terminal") {
                    Toggle("SSH", isOn: $host.sshEnabled)
                    if host.sshEnabled {
                        TextField("User", text: $host.sshUser).autocorrectionDisabled()
                            #if os(iOS)
                            .textInputAutocapitalization(.never)
                            #endif
                        TextField("Port", value: $host.sshPort, format: .number.grouping(.never))
                    }
                }
                Section("Desktop") {
                    Picker("Protocol", selection: $host.desktop) {
                        Text("None").tag(DesktopKind.none)
                        Text("VNC (Mac, Linux)").tag(DesktopKind.vnc)
                        Text("RDP (Linux/Fedora)").tag(DesktopKind.rdp)
                    }
                    .onChangeOf(host.desktop) { new in host.desktopPort = new == .rdp ? 3389 : 5900 }
                    if host.desktop != .none {
                        TextField(host.desktop == .vnc ? "User (your Mac account; empty for VNC password)" : "User", text: $host.desktopUser)
                            .autocorrectionDisabled()
                            #if os(iOS)
                            .textInputAutocapitalization(.never)
                            #endif
                        TextField("Port", value: $host.desktopPort, format: .number.grouping(.never))
                    }
                }
            }
            .formStyle(.grouped)
            .navigationTitle(host.name.isEmpty ? "New Host" : host.name)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel", action: onCancel) }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Save") { onSave(host) }.disabled(host.address.trimmingCharacters(in: .whitespaces).isEmpty)
                }
            }
        }
        #if os(macOS)
        .frame(minWidth: 460, minHeight: 520)
        #endif
    }
}

/// Clips to the view, but not at the screen's edges: a desktop that reaches under the
/// home indicator or the camera housing (iOS) mustn't be cut off there.
private struct ClipKeepingEdges: ViewModifier {
    func body(content: Content) -> some View {
        #if os(iOS)
        content.mask { Rectangle().ignoresSafeArea() }
        #else
        content.clipped()
        #endif
    }
}
