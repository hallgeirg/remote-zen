import SwiftTerm
import SwiftUI

/// Connects a SwiftTerm view to an SSH session in the core.
final class TerminalController: NSObject, TerminalOutput, TerminalViewDelegate, @unchecked Sendable {
    var session: Terminal?
    var onClosed: ((String?) -> Void)?
    private weak var view: SwiftTerm.TerminalView?
    private var pending = Data()
    private let lock = NSLock()

    func attach(_ v: SwiftTerm.TerminalView) {
        view = v
        v.terminalDelegate = self
        lock.lock(); let early = pending; pending = Data(); lock.unlock()
        if !early.isEmpty { v.feed(byteArray: ArraySlice(early)) }
        let t = v.getTerminal()
        sizeChanged(source: v, newCols: t.cols, newRows: t.rows)
    }

    // MARK: TerminalOutput (background thread)

    func output(data: Data) {
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            if let v = self.view {
                v.feed(byteArray: ArraySlice(data))
            } else {
                self.lock.lock(); self.pending.append(data); self.lock.unlock()
            }
        }
    }

    func closed(reason: String?) {
        DispatchQueue.main.async { [weak self] in self?.onClosed?(reason) }
    }

    // MARK: TerminalViewDelegate

    func send(source: SwiftTerm.TerminalView, data: ArraySlice<UInt8>) {
        session?.write(data: Data(data))
    }
    func sizeChanged(source: SwiftTerm.TerminalView, newCols: Int, newRows: Int) {
        // SwiftTerm reports negative sizes while its view is still zero-sized (it is when
        // SwiftUI first places it beside another open session): ignore those.
        guard newCols > 0, newRows > 0 else { return }
        session?.resize(cols: UInt32(newCols), rows: UInt32(newRows))
    }
    func setTerminalTitle(source: SwiftTerm.TerminalView, title: String) {}
    func hostCurrentDirectoryUpdate(source: SwiftTerm.TerminalView, directory: String?) {}
    func scrolled(source: SwiftTerm.TerminalView, position: Double) {}
    func requestOpenLink(source: SwiftTerm.TerminalView, link: String, params: [String: String]) {
        if let url = URL(string: link) { openURL(url) }
    }
    func bell(source: SwiftTerm.TerminalView) {}
    func clipboardCopy(source: SwiftTerm.TerminalView, content: Data) {
        guard let s = String(data: content, encoding: .utf8) else { return }
        #if os(macOS)
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(s, forType: .string)
        #else
        UIPasteboard.general.string = s
        #endif
    }
    func iTermContent(source: SwiftTerm.TerminalView, content: ArraySlice<UInt8>) {}
    func rangeChanged(source: SwiftTerm.TerminalView, startY: Int, endY: Int) {}
}

func openURL(_ url: URL) {
    #if os(macOS)
    NSWorkspace.shared.open(url)
    #else
    UIApplication.shared.open(url)
    #endif
}

#if os(macOS)
struct TerminalHostView: NSViewRepresentable {
    let controller: TerminalController
    var active = true
    func makeNSView(context: Context) -> SwiftTerm.TerminalView {
        let v = SwiftTerm.TerminalView(frame: NSRect(x: 0, y: 0, width: 800, height: 500))
        v.font = NSFont.monospacedSystemFont(ofSize: 13, weight: .regular)
        controller.attach(v)
        DispatchQueue.main.async { v.window?.makeFirstResponder(v) }
        return v
    }
    func makeCoordinator() -> ActiveState { ActiveState() }
    func updateNSView(_ v: SwiftTerm.TerminalView, context: Context) {
        v.isHidden = !active
        if active && !context.coordinator.wasActive { DispatchQueue.main.async { v.window?.makeFirstResponder(v) } }
        context.coordinator.wasActive = active
    }
}
#else
struct TerminalHostView: UIViewRepresentable {
    let controller: TerminalController
    var active = true
    func makeUIView(context: Context) -> SwiftTerm.TerminalView {
        let v = SwiftTerm.TerminalView(frame: CGRect(x: 0, y: 0, width: 400, height: 600))
        v.font = UIFont.monospacedSystemFont(ofSize: 13, weight: .regular)
        controller.attach(v)
        DispatchQueue.main.async { _ = v.becomeFirstResponder() }
        return v
    }
    func makeCoordinator() -> ActiveState { ActiveState() }
    func updateUIView(_ v: SwiftTerm.TerminalView, context: Context) {
        v.isHidden = !active
        if active && !context.coordinator.wasActive { _ = v.becomeFirstResponder() }
        if !active && context.coordinator.wasActive { _ = v.resignFirstResponder() }
        context.coordinator.wasActive = active
    }
}
#endif
