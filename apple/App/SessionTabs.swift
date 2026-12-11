import SwiftUI

/// Open sessions as tabs across the top of the main window. Click to show one, drag
/// to reorder, × to disconnect; right-click for Rename…, Open in New Window and
/// Disconnect. Cmd+1…9 and Cmd+Shift+[ ] (Session menu) switch tabs.
struct SessionTabs: View {
    @EnvironmentObject var model: AppModel
    let onRename: (OpenSession) -> Void
    let onDetach: ((OpenSession) -> Void)?
    let onShowWindow: (OpenSession) -> Void
    let onClose: (OpenSession) -> Void

    var body: some View {
        ScrollViewReader { proxy in
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 4) {
                    ForEach(model.sessions) { s in
                        let detached = model.detached.contains(s.id)
                        SessionTab(session: s.model, title: s.title,
                                   selected: model.selection == s.id, detached: detached,
                                   onSelect: { model.selection = s.id },
                                   onClose: { onClose(s) })
                            .id(s.id)
                            .draggable(s.id)
                            .dropDestination(for: String.self) { ids, _ in
                                guard let id = ids.first, model.sessions.contains(where: { $0.id == id }) else { return false }
                                withAnimation(.snappy) { model.moveSession(id, to: s.id) }
                                return true
                            }
                            .contextMenu {
                                Button("Rename…") { onRename(s) }
                                if detached {
                                    Button("Show Window") { onShowWindow(s) }
                                } else if let onDetach {
                                    Button("Open in New Window") { onDetach(s) }
                                }
                                Divider()
                                Button("Disconnect") { onClose(s) }
                            }
                    }
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 5)
            }
            .onChange(of: model.selection) { _, id in
                if let id, model.sessions.contains(where: { $0.id == id }) {
                    withAnimation { proxy.scrollTo(id) }
                }
            }
        }
        .background(.bar)
    }
}

/// One tab: what kind of session, its name, whether it's up, and a close button.
struct SessionTab: View {
    @ObservedObject var session: SessionModel
    let title: String
    let selected: Bool
    let detached: Bool
    let onSelect: () -> Void
    let onClose: () -> Void
    @State private var hovering = false

    var body: some View {
        HStack(spacing: 6) {
            StatusDot(phase: session.phase)
            Image(systemName: session.kind == .terminal ? "terminal" : "display")
                .foregroundStyle(.secondary)
            Text(title)
                .lineLimit(1)
                .truncationMode(.middle)
                .fontWeight(selected ? .semibold : .regular)
            if detached {
                Image(systemName: "macwindow").foregroundStyle(.secondary)
                    .help("In its own window")
            }
            Spacer(minLength: 0)
            Button(action: onClose) {
                Image(systemName: "xmark")
                    .font(.caption2.weight(.bold))
                    .frame(width: 16, height: 16)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.borderless)
            .help("Disconnect")
            .opacity(hovering || selected ? 1 : 0)
        }
        .font(.callout)
        .padding(.leading, 10)
        .padding(.trailing, 6)
        .frame(minWidth: 140, maxWidth: 240, minHeight: 28)
        .background(
            RoundedRectangle(cornerRadius: 7)
                .fill(selected ? Color.accentColor.opacity(0.2) : Color.primary.opacity(hovering ? 0.08 : 0.04))
        )
        .contentShape(RoundedRectangle(cornerRadius: 7))
        .onTapGesture(perform: onSelect)
        .onHover { hovering = $0 }
        .help("\(title): \(session.statusText)\(detached ? ", in its own window" : "")")
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(selected ? [.isButton, .isSelected] : .isButton)
    }
}

/// Green when connected, a spinner while connecting, orange when it waits for you,
/// grey when it's over.
struct StatusDot: View {
    let phase: SessionModel.Phase
    var body: some View {
        switch phase {
        case .connecting:
            ProgressView().controlSize(.mini).frame(width: 8, height: 8)
        default:
            Circle().fill(color).frame(width: 8, height: 8)
        }
    }
    private var color: Color {
        switch phase {
        case .terminal, .desktop: .green
        case .needsLogin, .needsUnlock, .trust: .orange
        case .failed: .red
        case .ended, .connecting: .gray
        }
    }
}

extension SessionModel {
    var statusText: String {
        switch phase {
        case .connecting: "Connecting…"
        case .needsLogin, .needsUnlock: "Waiting for login"
        case .trust: "Waiting for you"
        case .failed: "Couldn't connect"
        case .ended: "Disconnected"
        case .terminal, .desktop: "Connected"
        }
    }
}

/// The Session menu: switch tabs from the keyboard.
struct SessionCommands: Commands {
    @ObservedObject var model: AppModel
    var body: some Commands {
        CommandMenu("Session") {
            Button("Show Next Session") { model.selectSession(offset: 1) }
                .keyboardShortcut("]", modifiers: [.command, .shift])
                .disabled(model.sessions.isEmpty)
            Button("Show Previous Session") { model.selectSession(offset: -1) }
                .keyboardShortcut("[", modifiers: [.command, .shift])
                .disabled(model.sessions.isEmpty)
            if !model.sessions.isEmpty { Divider() }
            ForEach(Array(model.sessions.prefix(9).enumerated()), id: \.element.id) { i, s in
                Button(s.title) { model.selection = s.id }
                    .keyboardShortcut(KeyEquivalent(Character("\(i + 1)")), modifiers: .command)
            }
        }
    }
}
