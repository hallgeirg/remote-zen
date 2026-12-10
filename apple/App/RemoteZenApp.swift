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
        // Certificates pinned during sessions are kept too (see DataBackup).
        .onChange(of: phase) { _, p in if p != .active { model.backUp() } }
        #if os(macOS)
        .defaultSize(width: 1100, height: 720)
        #endif
    }
}

enum SessionKind: String, Hashable {
    case terminal, desktop
}

struct ContentView: View {
    @EnvironmentObject var model: AppModel
    @State private var selection: String?
    @State private var editing: Host?

    var body: some View {
        NavigationSplitView {
            List(selection: $selection) {
                Section("Hosts") {
                    if model.hosts.isEmpty {
                        Text("No hosts yet. Add one with +, or from your tailnet below.")
                            .font(.callout).foregroundStyle(.secondary)
                    }
                    ForEach(model.hosts) { h in
                        NavigationLink(value: h.id) { HostRow(host: h) }
                            .contextMenu {
                                Button("Edit…") { editing = h }
                                Button("Delete", role: .destructive) { model.delete(h) }
                            }
                    }
                }
                TailnetSection(onAdded: { h in selection = h.id; editing = h })
            }
            .navigationTitle("Remote Zen")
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
            if let id = selection, let h = model.hosts.first(where: { $0.id == id }) {
                HostDetail(host: h, onEdit: { editing = h }).id(h.id)
            } else {
                ContentUnavailableView("Pick a host", systemImage: "desktopcomputer",
                                       description: Text("Each host has two ways in: Terminal and Desktop."))
            }
        }
        .sheet(item: $editing) { h in
            HostEditor(host: h) { saved in model.save(saved); selection = saved.id; editing = nil } onCancel: { editing = nil }
        }
        .alert("Something went wrong", isPresented: Binding(get: { model.errorMessage != nil }, set: { if !$0 { model.errorMessage = nil } })) {
            Button("OK") { model.errorMessage = nil }
        } message: { Text(model.errorMessage ?? "") }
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
            HStack(spacing: 6) {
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
}

// MARK: - Tailnet

struct TailnetSection: View {
    @EnvironmentObject var model: AppModel
    let onAdded: (Host) -> Void
    @State private var adding: String?

    var body: some View {
        Section("Tailnet") {
            switch model.tailnet.state {
            case "Off":
                Button { model.startTailnet() } label: { Label("Connect to Tailscale", systemImage: "network") }
            case "Running":
                if let me = model.tailnet.selfName {
                    Text("This device: \(me)").font(.caption).foregroundStyle(.secondary)
                }
                ForEach(model.peers.filter(\.online), id: \.dnsName) { p in
                    HStack {
                        VStack(alignment: .leading) {
                            Text(p.name)
                            Text(p.os).font(.caption).foregroundStyle(.secondary)
                        }
                        Spacer()
                        if model.hosts.contains(where: { $0.address == p.dnsName }) {
                            Image(systemName: "checkmark").foregroundStyle(.secondary)
                        } else if adding == p.dnsName {
                            ProgressView().controlSize(.small)
                        } else {
                            Button("Add") {
                                adding = p.dnsName
                                Task { let h = await model.addFromTailnet(p); adding = nil; onAdded(h) }
                            }
                            .buttonStyle(.borderless)
                        }
                    }
                }
            default:
                if let url = model.tailnet.authUrl.flatMap(URL.init(string:)) {
                    Button { openURL(url) } label: { Label("Sign in to Tailscale", systemImage: "person.badge.key") }
                } else {
                    HStack { ProgressView().controlSize(.small); Text(model.tailnet.state.isEmpty ? "Starting…" : model.tailnet.state) }
                }
            }
        }
    }
}

// MARK: - Host detail

struct HostDetail: View {
    let host: Host
    let onEdit: () -> Void
    @State private var active: SessionKind?

    var body: some View {
        Group {
            if let kind = active {
                SessionScreen(host: host, kind: kind) { active = nil }
            } else {
                VStack(spacing: 24) {
                    VStack(spacing: 4) {
                        Text(host.name.isEmpty ? host.address : host.name).font(.largeTitle.bold())
                        Text(host.address + (host.tailnet ? " · via Tailscale" : "")).foregroundStyle(.secondary)
                    }
                    HStack(spacing: 16) {
                        if host.sshEnabled {
                            BigButton(title: "Terminal", subtitle: "SSH\(host.sshUser.isEmpty ? "" : " as \(host.sshUser)")", icon: "terminal") { active = .terminal }
                        }
                        if host.desktop != .none {
                            BigButton(title: "Desktop", subtitle: host.desktop == .rdp ? "RDP" : "VNC", icon: "display") { active = .desktop }
                        }
                    }
                    Button("Edit Host…", action: onEdit)
                }
                .padding()
            }
        }
        .navigationTitle(host.name.isEmpty ? host.address : host.name)
    }
}

struct BigButton: View {
    let title: String, subtitle: String, icon: String
    let action: () -> Void
    var body: some View {
        Button(action: action) {
            VStack(spacing: 8) {
                Image(systemName: icon).font(.system(size: 34))
                Text(title).font(.headline)
                Text(subtitle).font(.caption).foregroundStyle(.secondary)
            }
            .frame(width: 150, height: 130)
        }
        .buttonStyle(.bordered)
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
                    .onChange(of: host.desktop) { _, new in host.desktopPort = new == .rdp ? 3389 : 5900 }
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
