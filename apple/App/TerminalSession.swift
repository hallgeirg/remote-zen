import SwiftTerm
import SwiftUI
import UniformTypeIdentifiers

/// Connects a SwiftTerm view to an SSH session in the core.
final class TerminalController: NSObject, TerminalOutput, TerminalViewDelegate, @unchecked Sendable {
    var session: Terminal?
    var onClosed: ((String?) -> Void)?
    /// Files dropped on the terminal (main thread). `temporary`: our own copies, delete after use.
    var onDropFiles: ((_ urls: [URL], _ temporary: Bool) -> Void)?
    /// A file drag entered (true) or left (false) the terminal.
    var onDropTargeted: ((Bool) -> Void)?
    /// The terminal's view, made once and kept: moving the session to another window
    /// moves this same view, so the screen and scrollback come along.
    private var view: SwiftTerm.TerminalView?
    private var pending = Data()
    private let lock = NSLock()

    /// This session's terminal view (made on first use).
    @MainActor func terminalView() -> SwiftTerm.TerminalView {
        if let v = view { return v }
        #if os(macOS)
        let v = RZTerminalView(frame: NSRect(x: 0, y: 0, width: 800, height: 500))
        v.font = NSFont.monospacedSystemFont(ofSize: 13, weight: .regular)
        #else
        let v = RZTerminalView(frame: CGRect(x: 0, y: 0, width: 400, height: 600))
        v.font = UIFont.monospacedSystemFont(ofSize: 13, weight: .regular)
        #endif
        v.controller = self
        attach(v)
        return v
    }

    private func attach(_ v: SwiftTerm.TerminalView) {
        view = v
        v.terminalDelegate = self
        lock.lock(); let early = pending; pending = Data(); lock.unlock()
        if !early.isEmpty { v.feed(byteArray: ArraySlice(early)) }
        let t = v.getTerminal()
        sizeChanged(source: v, newCols: t.cols, newRows: t.rows)
    }

    /// The tab was closed: lets go of the view, so its screen and scrollback are freed
    /// when the window drops it, without waiting for the connection to wind down. Not
    /// for a session that only moves to another window: that keeps its view.
    @MainActor func discardView() {
        guard let v = view else { return }
        view = nil
        Self.retire(v)
    }

    /// Ends a view's own upkeep; it must not be shown again after this. SwiftTerm's iOS
    /// view is the target of a display link it puts on the run loop and never takes off,
    /// and a display link keeps its target (paused or not) until it is invalidated. Only
    /// `updateUiClosed()` does that: without it the view lives until the app quits. The
    /// Mac view has no display link.
    @MainActor private static func retire(_ v: SwiftTerm.TerminalView) {
        #if os(iOS)
        v.updateUiClosed()
        #endif
    }

    deinit {
        // Every other way a session ends (the remote side hangs up, Reconnect replaces
        // it) drops the controller. The last reference can go on the core's thread, which
        // holds the controller until the session is over, but a view is retired and
        // freed on the main thread. So the view is handed over whole: this thread keeps
        // no reference of its own (not in `view`, not in a local) that it could be the
        // last to drop, after the main thread is done.
        guard let last = view.map(Unmanaged.passRetained) else { return }
        view = nil
        DispatchQueue.main.async { TerminalController.retire(last.takeRetainedValue()) }
    }

    // MARK: TerminalOutput (background thread)

    func output(data: Data) {
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            let (bytes, links) = self.linkFilter.filter(self.kittyFilter.filter([UInt8](data)))
            for l in links {
                if let url = URL(string: l), let scheme = url.scheme?.lowercased(), ["http", "https"].contains(scheme) {
                    self.onOpenLink?(url)
                }
            }
            if let v = self.view {
                v.feed(byteArray: ArraySlice(bytes))
            } else {
                self.lock.lock(); self.pending.append(contentsOf: bytes); self.lock.unlock()
            }
        }
    }
    /// Used on the main thread only (output arrives there in order).
    private var kittyFilter = KittyKeyFilter()
    private var linkFilter = OpenLinkFilter()
    /// A program on the remote side asked to open a link in a browser (main thread).
    var onOpenLink: ((URL) -> Void)?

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

/// Links in terminal output (OSC 8 hyperlinks) open with a plain click or tap, in the
/// default browser. SwiftTerm itself only opens them with Cmd+click (Mac).
extension SwiftTerm.TerminalView {
    /// The web link under a point in the view, if any (`visibleRow`: 0 is the top screen row).
    func webLink(col: Int, visibleRow: Int) -> URL? {
        guard let cd = getTerminal().getCharData(col: col, row: visibleRow),
              let payload = cd.getPayload() as? String,
              let semicolon = payload.firstIndex(of: ";") else { return nil }
        // The payload is "params;url".
        let link = String(payload[payload.index(after: semicolon)...])
        guard let url = URL(string: link) ?? link.addingPercentEncoding(withAllowedCharacters: .urlQueryAllowed).flatMap(URL.init(string:)),
              let scheme = url.scheme?.lowercased(), ["http", "https", "mailto"].contains(scheme) else { return nil }
        return url
    }

    /// One character cell, measured the way SwiftTerm does.
    var cellSize: CGSize {
        let ct = font as CTFont
        let height = ceil(CTFontGetAscent(ct) + CTFontGetDescent(ct) + CTFontGetLeading(ct))
        #if os(macOS)
        let width = font.advancement(forGlyph: font.glyph(withName: "W")).width
        #else
        let width = "W".size(withAttributes: [.font: font]).width
        #endif
        return CGSize(width: width, height: height)
    }
}

#if os(macOS)
/// Copy and paste with the Mac's own shortcuts: Cmd+C copies the selection, Cmd+V
/// pastes (Ctrl+C still goes to the remote shell). Also a right-click menu.
final class RZTerminalView: SwiftTerm.TerminalView {
    override init(frame: NSRect) {
        super.init(frame: frame)
        let click = NSClickGestureRecognizer(target: self, action: #selector(clicked(_:)))
        click.delaysPrimaryMouseButtonEvents = false // selecting text still works
        addGestureRecognizer(click)
        let t = CursorTracker()
        t.view = self
        tracker = t
        addTrackingArea(NSTrackingArea(rect: .zero, options: [.activeInKeyWindow, .mouseMoved, .mouseEnteredAndExited, .cursorUpdate, .inVisibleRect], owner: t, userInfo: nil))
        registerForDraggedTypes([.fileURL])
    }
    required init?(coder: NSCoder) { fatalError("not used") }
    private var tracker: CursorTracker?
    weak var controller: TerminalController?

    // Files dragged in from Finder are uploaded to the folder the shell is in.
    override func draggingEntered(_ s: NSDraggingInfo) -> NSDragOperation {
        controller?.onDropTargeted?(true)
        return .copy
    }
    override func draggingUpdated(_ s: NSDraggingInfo) -> NSDragOperation { .copy }
    override func draggingExited(_ s: NSDraggingInfo?) { controller?.onDropTargeted?(false) }
    override func performDragOperation(_ s: NSDraggingInfo) -> Bool {
        controller?.onDropTargeted?(false)
        let urls = s.draggingPasteboard.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL] ?? []
        guard !urls.isEmpty else { return false }
        controller?.onDropFiles?(urls, false)
        return true
    }

    /// The web link at a point in this view, if any.
    func link(at p: NSPoint) -> URL? {
        let cell = cellSize
        guard cell.width > 0, cell.height > 0, bounds.contains(p) else { return nil }
        return webLink(col: Int(p.x / cell.width), visibleRow: Int((bounds.height - p.y) / cell.height))
    }

    /// A plain click on a link opens it (Cmd+click is SwiftTerm's own).
    @objc private func clicked(_ g: NSClickGestureRecognizer) {
        guard g.state == .ended, !NSEvent.modifierFlags.contains(.command) else { return }
        if let url = link(at: g.location(in: self)) {
            NSWorkspace.shared.open(url)
        }
    }

    /// The mouse pointer over the terminal: a pointing hand over a link, the text
    /// beam over text, and the arrow over anything drawn on top of the terminal (the
    /// "wants to open a link" bar). SwiftTerm's own cursor handling can't be overridden
    /// (it isn't `open`) and gives the text beam everywhere, buttons on top included.
    final class CursorTracker: NSResponder {
        weak var view: RZTerminalView?
        override func mouseEntered(with e: NSEvent) { update(e) }
        override func mouseMoved(with e: NSEvent) { update(e) }
        override func cursorUpdate(with e: NSEvent) { update(e) }
        override func mouseExited(with e: NSEvent) {}

        private func update(_ e: NSEvent) {
            guard let v = view, let window = v.window, !v.isHiddenOrHasHiddenAncestor else { return }
            if let content = window.contentView,
               let hit = content.hitTest(content.superview?.convert(e.locationInWindow, from: nil) ?? e.locationInWindow),
               hit !== v, !hit.isDescendant(of: v) {
                NSCursor.arrow.set()
            } else if v.link(at: v.convert(e.locationInWindow, from: nil)) != nil {
                NSCursor.pointingHand.set()
            } else {
                NSCursor.iBeam.set()
            }
        }
    }

    override func performKeyEquivalent(with e: NSEvent) -> Bool {
        guard window?.firstResponder === self, e.type == .keyDown,
              e.modifierFlags.intersection(.deviceIndependentFlagsMask).subtracting([.capsLock, .numericPad, .function]) == .command
        else { return super.performKeyEquivalent(with: e) }
        switch e.charactersIgnoringModifiers?.lowercased() {
        case "c": if getSelection() != nil { copy(self) }; return true
        case "v": paste(self); return true
        case "a": selectAll(self); return true
        default: return super.performKeyEquivalent(with: e)
        }
    }

    override func menu(for event: NSEvent) -> NSMenu? {
        let m = NSMenu()
        let copyItem = NSMenuItem(title: "Copy", action: #selector(copy(_:)), keyEquivalent: "c")
        copyItem.target = self
        copyItem.isEnabled = getSelection() != nil
        m.addItem(copyItem)
        let pasteItem = NSMenuItem(title: "Paste", action: #selector(paste(_:)), keyEquivalent: "v")
        pasteItem.target = self
        m.addItem(pasteItem)
        m.addItem(.separator())
        let all = NSMenuItem(title: "Select All", action: #selector(selectAll(_:)), keyEquivalent: "a")
        all.target = self
        m.addItem(all)
        return m
    }
}

struct TerminalHostView: NSViewRepresentable {
    let controller: TerminalController
    var active = true
    /// A holder for the session's own terminal view (which outlives this window).
    func makeNSView(context: Context) -> NSView {
        let box = NSView()
        let v = controller.terminalView()
        v.removeFromSuperview()
        v.frame = box.bounds
        v.autoresizingMask = [.width, .height]
        v.isHidden = !active
        box.addSubview(v)
        DispatchQueue.main.async { v.window?.makeFirstResponder(v) }
        return box
    }
    func makeCoordinator() -> ActiveState { ActiveState() }
    func updateNSView(_ box: NSView, context: Context) {
        guard let v = box.subviews.first else { return }
        v.isHidden = !active
        if active && !context.coordinator.wasActive { DispatchQueue.main.async { v.window?.makeFirstResponder(v) } }
        context.coordinator.wasActive = active
    }
}
#else
/// Copy and paste with an iPad keyboard: Cmd+C copies the selection, Cmd+V pastes
/// (Ctrl+C still goes to the remote shell). Edit menu and touch: SwiftTerm's own copy/paste.
final class RZTerminalView: SwiftTerm.TerminalView {
    override init(frame: CGRect) {
        super.init(frame: frame)
        // SwiftTerm erases by filling with this colour before it draws. On iOS it starts
        // out clear, so old text stayed under the new (migueldeicaza/SwiftTerm#566).
        nativeBackgroundColor = .black
        let tap = UITapGestureRecognizer(target: self, action: #selector(tapped(_:)))
        tap.cancelsTouchesInView = false
        tap.delegate = linkTapDelegate
        addGestureRecognizer(tap)
        pointer.view = self
        addInteraction(UIPointerInteraction(delegate: pointer))
        // Files dropped from Files or another app are uploaded to the folder the shell is in.
        drop.targeted = { [weak self] t in self?.controller?.onDropTargeted?(t) }
        drop.dropped = { [weak self] urls in self?.controller?.onDropFiles?(urls, true) }
        addInteraction(UIDropInteraction(delegate: drop))
    }
    required init?(coder: NSCoder) { fatalError("not used") }
    private let linkTapDelegate = SimultaneousTaps()
    private let pointer = LinkPointer()
    private let drop = FileDrop()
    weak var controller: TerminalController?

    /// The web link at a point (content coordinates: row 0 is the top of the
    /// scrollback), and the cells it covers on that row.
    func link(at p: CGPoint) -> (url: URL, rect: CGRect)? {
        let cell = cellSize
        guard cell.width > 0, cell.height > 0, p.x >= 0, p.y >= 0 else { return nil }
        let t = getTerminal()
        let line = Int(p.y / cell.height)
        let row = line - t.buffer.yDisp
        let col = Int(p.x / cell.width)
        guard let url = webLink(col: col, visibleRow: row) else { return nil }
        var first = col, last = col
        while first > 0, webLink(col: first - 1, visibleRow: row) == url { first -= 1 }
        while last + 1 < t.cols, webLink(col: last + 1, visibleRow: row) == url { last += 1 }
        let rect = CGRect(x: CGFloat(first) * cell.width, y: CGFloat(line) * cell.height,
                          width: CGFloat(last - first + 1) * cell.width, height: cell.height)
        return (url, rect)
    }

    /// A tap on a link opens it.
    @objc private func tapped(_ g: UITapGestureRecognizer) {
        guard g.state == .ended else { return }
        if let l = link(at: g.location(in: self)) {
            UIApplication.shared.open(l.url)
        }
    }

    /// With a trackpad or mouse: the pointer highlights a link, and is a text beam over text.
    final class LinkPointer: NSObject, UIPointerInteractionDelegate {
        weak var view: RZTerminalView?
        func pointerInteraction(_ i: UIPointerInteraction, regionFor request: UIPointerRegionRequest, defaultRegion: UIPointerRegion) -> UIPointerRegion? {
            guard let v = view else { return nil }
            if let l = v.link(at: request.location) {
                return UIPointerRegion(rect: l.rect, identifier: "link \(l.rect)")
            }
            return UIPointerRegion(rect: v.bounds, identifier: "text")
        }
        func pointerInteraction(_ i: UIPointerInteraction, styleFor region: UIPointerRegion) -> UIPointerStyle? {
            guard let v = view else { return nil }
            if region.identifier as? String == "text" {
                return UIPointerStyle(shape: .verticalBeam(length: v.cellSize.height), constrainedAxes: [])
            }
            return UIPointerStyle(shape: .roundedRect(region.rect.insetBy(dx: -2, dy: 0), radius: 4), constrainedAxes: [])
        }
    }

    override var keyCommands: [UIKeyCommand]? {
        let commands = [
            UIKeyCommand(title: "Copy", action: #selector(copySelection), input: "c", modifierFlags: .command),
            UIKeyCommand(title: "Paste", action: #selector(paste(_:)), input: "v", modifierFlags: .command),
            UIKeyCommand(title: "Select All", action: #selector(selectAll(_:)), input: "a", modifierFlags: .command),
        ]
        for c in commands { c.wantsPriorityOverSystemBehavior = true }
        return (super.keyCommands ?? []) + commands
    }
    /// Cmd+C with nothing selected does nothing (Ctrl+C is the shell's interrupt).
    @objc private func copySelection() {
        if getSelection() != nil { copy(self) }
    }
}

/// Takes files dropped from Files or another app. The system's copies vanish when the
/// drop handler returns, so each is copied into a temporary folder of our own first;
/// `dropped` gets those copies (delete them after use).
final class FileDrop: NSObject, UIDropInteractionDelegate {
    var targeted: ((Bool) -> Void)?
    var dropped: (([URL]) -> Void)?

    func dropInteraction(_ i: UIDropInteraction, canHandle session: UIDropSession) -> Bool {
        session.hasItemsConforming(toTypeIdentifiers: [UTType.item.identifier])
    }
    func dropInteraction(_ i: UIDropInteraction, sessionDidEnter session: UIDropSession) { targeted?(true) }
    func dropInteraction(_ i: UIDropInteraction, sessionDidExit session: UIDropSession) { targeted?(false) }
    func dropInteraction(_ i: UIDropInteraction, sessionDidUpdate session: UIDropSession) -> UIDropProposal {
        UIDropProposal(operation: .copy)
    }
    func dropInteraction(_ i: UIDropInteraction, performDrop session: UIDropSession) {
        targeted?(false)
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("uploads/\(UUID().uuidString)", isDirectory: true)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let group = DispatchGroup()
        let lock = NSLock()
        var urls: [URL] = []
        for item in session.items {
            group.enter()
            _ = item.itemProvider.loadFileRepresentation(for: .item, openInPlace: false) { url, _, _ in
                defer { group.leave() }
                guard let url else { return }
                let dest = dir.appendingPathComponent(url.lastPathComponent)
                if (try? FileManager.default.copyItem(at: url, to: dest)) != nil {
                    lock.lock(); urls.append(dest); lock.unlock()
                }
            }
        }
        group.notify(queue: .main) { [weak self] in
            if urls.isEmpty { try? FileManager.default.removeItem(at: dir) } else { self?.dropped?(urls) }
        }
    }
}

/// Lets the link tap work alongside SwiftTerm's own tap handling.
final class SimultaneousTaps: NSObject, UIGestureRecognizerDelegate {
    func gestureRecognizer(_ g: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer) -> Bool { true }
}

struct TerminalHostView: UIViewRepresentable {
    let controller: TerminalController
    var active = true
    /// A holder for the session's own terminal view (which outlives this window).
    func makeUIView(context: Context) -> UIView {
        let box = UIView()
        let v = controller.terminalView()
        v.removeFromSuperview()
        v.frame = box.bounds
        v.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        v.isHidden = !active
        box.addSubview(v)
        DispatchQueue.main.async { _ = v.becomeFirstResponder() }
        return box
    }
    func makeCoordinator() -> ActiveState { ActiveState() }
    func updateUIView(_ box: UIView, context: Context) {
        guard let v = box.subviews.first else { return }
        v.isHidden = !active
        if active && !context.coordinator.wasActive { _ = v.becomeFirstResponder() }
        if !active && context.coordinator.wasActive { _ = v.resignFirstResponder() }
        context.coordinator.wasActive = active
    }
}
#endif
