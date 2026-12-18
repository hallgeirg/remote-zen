#if os(macOS)
import MetalKit
import UniformTypeIdentifiers
import SwiftUI

// MARK: - macOS input and views (AppKit)

final class DesktopMTKView: MTKView, DesktopCropProviding {
    weak var controller: DesktopController?
    /// A Separate Windows window: the part of the remote picture (pixels) it shows.
    var ownCrop: CGRect?
    private var tracking: NSTrackingArea?

    override var acceptsFirstResponder: Bool { true }
    override var isFlipped: Bool { true } // origin top-left, like the remote screen

    // Files dragged in from Finder are uploaded to the remote machine.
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

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let t = tracking { removeTrackingArea(t) }
        tracking = NSTrackingArea(rect: bounds, options: [.mouseMoved, .activeInKeyWindow, .inVisibleRect], owner: self)
        addTrackingArea(tracking!)
    }

    private func send(_ e: NSEvent) {
        controller?.pointer(at: convert(e.locationInWindow, from: nil), in: bounds.size, from: self)
    }
    private func press(_ bit: UInt8, _ down: Bool, _ e: NSEvent) {
        guard let c = controller else { return }
        if down { c.buttons |= bit } else { c.buttons &= ~bit }
        send(e)
    }

    override func mouseMoved(with e: NSEvent) { send(e) }
    override func mouseDragged(with e: NSEvent) { send(e) }
    override func rightMouseDragged(with e: NSEvent) { send(e) }
    override func otherMouseDragged(with e: NSEvent) { send(e) }
    override func mouseDown(with e: NSEvent) { window?.makeFirstResponder(self); press(Buttons.left, true, e) }
    override func mouseUp(with e: NSEvent) { press(Buttons.left, false, e) }
    override func rightMouseDown(with e: NSEvent) { press(Buttons.right, true, e) }
    override func rightMouseUp(with e: NSEvent) { press(Buttons.right, false, e) }
    override func otherMouseDown(with e: NSEvent) { press(Buttons.middle, true, e) }
    override func otherMouseUp(with e: NSEvent) { press(Buttons.middle, false, e) }

    private var scrollY: CGFloat = 0, scrollX: CGFloat = 0
    override func scrollWheel(with e: NSEvent) {
        let p = convert(e.locationInWindow, from: nil)
        let step: CGFloat = e.hasPreciseScrollingDeltas ? 30 : 1
        scrollY += e.scrollingDeltaY; scrollX += e.scrollingDeltaX
        while abs(scrollY) >= step {
            controller?.scroll(at: p, in: bounds.size, bit: scrollY > 0 ? Buttons.wheelUp : Buttons.wheelDown, times: 1, from: self)
            scrollY -= scrollY > 0 ? step : -step
        }
        while abs(scrollX) >= step {
            controller?.scroll(at: p, in: bounds.size, bit: scrollX > 0 ? Buttons.wheelLeft : Buttons.wheelRight, times: 1, from: self)
            scrollX -= scrollX > 0 ? step : -step
        }
    }

    private func text(_ e: NSEvent) -> String? {
        e.modifierFlags.intersection([.command, .control]).isEmpty ? e.characters : nil
    }
    override func keyDown(with e: NSEvent) {
        guard let hid = macKeyCodeToHID[e.keyCode] else { return }
        controller?.key(hid, text: text(e), down: true)
    }
    override func keyUp(with e: NSEvent) {
        guard let hid = macKeyCodeToHID[e.keyCode] else { return }
        controller?.key(hid, text: nil, down: false)
    }
    override func flagsChanged(with e: NSEvent) {
        guard let hid = macKeyCodeToHID[e.keyCode] else { return }
        let flag: NSEvent.ModifierFlags
        switch e.keyCode {
        case 56, 60: flag = .shift
        case 59, 62: flag = .control
        case 58, 61: flag = .option
        case 55, 54: flag = .command
        case 57: flag = .capsLock
        default: return
        }
        let down = e.modifierFlags.contains(flag)
        controller?.key(hid, text: nil, down: down)
        if e.keyCode == 57 { controller?.session?.key(hidUsage: hid, text: nil, down: !down) } // caps lock: send the toggle as a tap
    }
    // Let Cmd-key combinations reach the remote machine instead of our menus.
    override func performKeyEquivalent(with e: NSEvent) -> Bool {
        guard window?.firstResponder === self, e.type == .keyDown, e.modifierFlags.contains(.command) else { return false }
        if ["q", "w", "`"].contains(e.charactersIgnoringModifiers ?? "") { return false } // keep quit/close/window cycling local
        // Cmd+Option+← / →: switch between a Mac's displays.
        if e.modifierFlags.contains(.option), e.keyCode == 123 || e.keyCode == 124, let f = controller?.onSwitchDisplay {
            f(e.keyCode == 123 ? -1 : 1)
            return true
        }
        keyDown(with: e)
        // AppKit sends no keyUp for Command shortcuts: let go here, or the remote side
        // would think the key is still held (and repeat it).
        if let hid = macKeyCodeToHID[e.keyCode] { controller?.key(hid, text: nil, down: false) }
        return true
    }
}

struct DesktopHostView: NSViewRepresentable {
    let controller: DesktopController
    var active = true
    func makeNSView(context: Context) -> DesktopMTKView {
        let v = DesktopMTKView(frame: .zero)
        v.controller = controller
        v.registerForDraggedTypes([.fileURL])
        controller.configure(v)
        DispatchQueue.main.async { v.window?.makeFirstResponder(v) }
        return v
    }
    func makeCoordinator() -> ActiveState { ActiveState() }
    func updateNSView(_ v: DesktopMTKView, context: Context) {
        // Another session is shown: step aside, and take the keyboard back when shown again.
        v.isHidden = !active
        if active && !context.coordinator.wasActive { DispatchQueue.main.async { v.window?.makeFirstResponder(v) } }
        context.coordinator.wasActive = active
    }
}

/// Separate Windows: a window for each of a Mac's other displays, cut from the one
/// picture of all displays side by side (same connection, same keyboard and mouse).
final class DisplayWindows: NSObject, NSWindowDelegate {
    struct Item { let title: String; let crop: CGRect; let points: CGSize }
    private var windows: [NSWindow] = []
    private var closingAll = false
    /// The user closed one of the windows.
    var onUserClosed: (() -> Void)?

    var isOpen: Bool { !windows.isEmpty }

    func open(_ items: [Item], controller: DesktopController) {
        closeAll()
        let visible = NSScreen.main?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
        for (i, it) in items.enumerated() {
            let v = DesktopMTKView(frame: .zero)
            v.controller = controller
            v.ownCrop = it.crop
            v.registerForDraggedTypes([.fileURL])
            controller.configure(v, primary: false)
            let s = min(1, visible.width * 0.8 / it.points.width, visible.height * 0.8 / it.points.height)
            let size = NSSize(width: it.points.width * s, height: it.points.height * s)
            let w = NSWindow(contentRect: NSRect(origin: .zero, size: size),
                             styleMask: [.titled, .closable, .miniaturizable, .resizable], backing: .buffered, defer: false)
            w.title = it.title
            w.contentView = v
            w.contentAspectRatio = it.points
            w.isReleasedWhenClosed = false
            w.tabbingMode = .disallowed
            w.delegate = self
            w.setFrameOrigin(NSPoint(x: visible.midX - size.width / 2 + CGFloat(i * 30), y: visible.midY - size.height / 2 - CGFloat(i * 30)))
            w.makeKeyAndOrderFront(nil)
            w.makeFirstResponder(v)
            windows.append(w)
        }
    }

    func closeAll() {
        closingAll = true
        for w in windows { w.close() }
        windows = []
        closingAll = false
    }

    func windowWillClose(_ n: Notification) {
        guard !closingAll, let w = n.object as? NSWindow else { return }
        windows.removeAll { $0 === w }
        DispatchQueue.main.async { [weak self] in self?.onUserClosed?() }
    }
}
#endif
