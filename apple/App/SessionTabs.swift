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

    /// Each tab's frame in the bar, for reordering by dragging (Mac).
    @State private var frames: [String: CGRect] = [:]
    /// The tab being dragged, and where its middle was when the drag began.
    @State private var dragging: String?
    @State private var dragStartMid: CGFloat = 0
    @State private var dragX: CGFloat = 0

    var body: some View {
        // No ScrollView: on macOS 15 its AppKit clip view sat on top of the tabs and
        // took every click. The tabs share the bar's width instead, as in Safari.
        HStack(spacing: 4) {
            ForEach(model.sessions) { s in
                let detached = model.detached.contains(s.id)
                SessionTab(session: s.model, title: s.title,
                           selected: model.selection == s.id, detached: detached,
                           onSelect: { model.selection = s.id },
                           onClose: { onClose(s) })
                    // Measured outside the offset, so dragging doesn't feed back into it.
                    .offset(x: dragging == s.id ? dragX - (frames[s.id]?.midX ?? dragStartMid) : 0)
                    .background(GeometryReader { g in
                        Color.clear.preference(key: TabFrames.self, value: [s.id: g.frame(in: .named("tabs"))])
                    })
                    .zIndex(dragging == s.id ? 1 : 0)
                    .modifier(Reorder(id: s.id, drag: drag))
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
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 5)
        .coordinateSpace(name: "tabs")
        .onPreferenceChange(TabFrames.self) { frames = $0 }
        .frame(maxWidth: .infinity)
        .background(.bar)
    }

    /// Dragging a tab sideways moves it: it follows the pointer, and takes the place
    /// of the tab its middle is over.
    private func drag(_ id: String, _ phase: Reorder.Phase) {
        switch phase {
        case .changed(let dx):
            if dragging != id {
                dragging = id
                dragStartMid = frames[id]?.midX ?? 0
            }
            dragX = dragStartMid + dx
            // Swap once the middle of the dragged tab passes the middle of the next one in
            // the direction of the drag. (Right after a swap the frames are briefly the old
            // ones: checking the direction keeps that from swapping straight back.)
            if let (target, f) = frames.first(where: { $0.key != id && $0.value.minX < dragX && dragX < $0.value.maxX }),
               let from = model.sessions.firstIndex(where: { $0.id == id }),
               let to = model.sessions.firstIndex(where: { $0.id == target }),
               to > from ? dragX > f.midX : dragX < f.midX {
                withAnimation(.snappy(duration: 0.2)) { model.moveSession(id, to: target) }
            }
        case .ended:
            withAnimation(.snappy(duration: 0.2)) { dragging = nil }
        }
    }
}

private struct TabFrames: PreferenceKey {
    static let defaultValue: [String: CGRect] = [:]
    static func reduce(value: inout [String: CGRect], nextValue: () -> [String: CGRect]) {
        value.merge(nextValue()) { $1 }
    }
}

/// Reordering tabs by dragging. Mac: a drag gesture of our own (SwiftUI's
/// `.draggable` there swallowed clicks on the tabs). iPad: the system's drag and
/// drop (touch and hold, then drag), so a plain swipe still scrolls the tab bar.
private struct Reorder: ViewModifier {
    enum Phase { case changed(CGFloat), ended }
    let id: String
    let drag: (String, Phase) -> Void
    @EnvironmentObject var model: AppModel

    func body(content: Content) -> some View {
        #if os(macOS)
        // Alongside the tab's button (on macOS 15 the button otherwise took the drag).
        content.simultaneousGesture(
            DragGesture(minimumDistance: 6, coordinateSpace: .named("tabs"))
                .onChanged { drag(id, .changed($0.translation.width)) }
                .onEnded { _ in drag(id, .ended) }
        )
        #else
        content
            .draggable(id)
            .dropDestination(for: String.self) { ids, _ in
                guard let from = ids.first, model.sessions.contains(where: { $0.id == from }) else { return false }
                withAnimation(.snappy) { model.moveSession(from, to: id) }
                return true
            }
        #endif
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
            // A real button, not a tap gesture: on the Mac a tap gesture here missed clicks.
            Button(action: onSelect) {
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
                }
                .padding(.leading, 10)
                .frame(maxHeight: .infinity)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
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
        .padding(.trailing, 6)
        .frame(minWidth: 60, maxWidth: 240, minHeight: 28, maxHeight: 28)
        .background(
            RoundedRectangle(cornerRadius: 7)
                .fill(selected ? Color.accentColor.opacity(0.2) : Color.primary.opacity(hovering ? 0.08 : 0.04))
        )
        .contentShape(RoundedRectangle(cornerRadius: 7))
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
