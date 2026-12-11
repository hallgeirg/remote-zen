import MetalKit
import UniformTypeIdentifiers
import SwiftUI

/// Receives the remote picture from the core and draws it with Metal,
/// aspect-fit in the view. Also turns mouse/touch/keyboard into core input.
final class DesktopController: NSObject, DesktopOutput, MTKViewDelegate, @unchecked Sendable {
    var session: Desktop?
    var onClosed: ((String?) -> Void)?
    /// Files dropped on the remote picture (main thread). `temporary`: our own copies, delete after use.
    var onDropFiles: ((_ urls: [URL], _ temporary: Bool) -> Void)?
    /// A drag with files is over the picture (true) or has left it (false).
    var onDropTargeted: ((Bool) -> Void)?
    weak var view: MTKView?

    private let device = MTLCreateSystemDefaultDevice()!
    private lazy var queue = device.makeCommandQueue()!
    private lazy var pipeline: MTLRenderPipelineState = makePipeline()
    private let lock = NSLock()
    private var texture: MTLTexture?
    private(set) var remoteSize = CGSize(width: 0, height: 0)
    var buttons: UInt8 = 0

    // MARK: DesktopOutput (background thread)

    func resized(width: UInt32, height: UInt32) {
        let d = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .bgra8Unorm, width: Int(width), height: Int(height), mipmapped: false)
        d.usage = [.shaderRead]
        #if os(macOS)
        d.storageMode = .managed
        #else
        d.storageMode = .shared
        #endif
        let t = device.makeTexture(descriptor: d)
        lock.lock(); texture = t; remoteSize = CGSize(width: Int(width), height: Int(height)); lock.unlock()
        redraw()
    }

    func frame(x: UInt32, y: UInt32, w: UInt32, h: UInt32, bgra: Data) {
        lock.lock()
        if let t = texture, Int(x + w) <= t.width, Int(y + h) <= t.height {
            bgra.withUnsafeBytes { p in
                t.replace(region: MTLRegionMake2D(Int(x), Int(y), Int(w), Int(h)), mipmapLevel: 0,
                          withBytes: p.baseAddress!, bytesPerRow: Int(w) * 4)
            }
        }
        lock.unlock()
        redraw()
    }

    func frameInPlace(x: UInt32, y: UInt32, w: UInt32, h: UInt32, address: UInt64, stride: UInt32) {
        // The core's own picture memory, valid only during this call: straight into the texture.
        guard let p = UnsafeRawPointer(bitPattern: UInt(address)) else { return }
        lock.lock()
        if let t = texture, Int(x + w) <= t.width, Int(y + h) <= t.height {
            t.replace(region: MTLRegionMake2D(Int(x), Int(y), Int(w), Int(h)), mipmapLevel: 0,
                      withBytes: p, bytesPerRow: Int(stride))
        }
        lock.unlock()
        redraw()
    }

    /// Text copied on the remote desktop: put it on this device's clipboard.
    func clipboard(text: String) {
        DispatchQueue.main.async { [weak self] in
            #if os(macOS)
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(text, forType: .string)
            self?.pasteboardCount = NSPasteboard.general.changeCount
            #else
            UIPasteboard.general.string = text
            self?.pasteboardCount = UIPasteboard.general.changeCount
            #endif
        }
    }

    func closed(reason: String?) {
        DispatchQueue.main.async { [weak self] in
            self?.stopClipboardSync()
            self?.onClosed?(reason)
        }
    }

    // MARK: clipboard, this device → remote (main thread)

    /// Set for Macs (their Screen Sharing ignores VNC's clipboard): puts text on the
    /// remote clipboard another way and calls back (any thread) when it's there.
    var setRemoteClipboard: ((String, @escaping () -> Void) -> Void)?
    /// Set for Macs: fetches the remote clipboard (after a copy there).
    var readRemoteClipboard: (() -> Void)?
    /// `setRemoteClipboard` calls not finished yet.
    private var pushing = 0
    /// Keys held back until the clipboard has reached the remote side (a paste waits for it).
    private var held: [(hid: UInt16, text: String?, down: Bool)]?
    private var holdId = 0

    private var clipTimer: Timer?
    /// The pasteboard's change count when last sent (or set from the remote side).
    private var pasteboardCount = -1

    /// While the session is open, text copied on this device is offered to the remote desktop.
    func startClipboardSync() {
        stopClipboardSync()
        sendClipboardIfChanged()
        clipTimer = Timer.scheduledTimer(withTimeInterval: 0.5, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.sendClipboardIfChanged() }
        }
    }

    func stopClipboardSync() {
        clipTimer?.invalidate()
        clipTimer = nil
    }

    func sendClipboardIfChanged() {
        #if os(macOS)
        guard NSApp.isActive else { return }
        let pb = NSPasteboard.general
        guard pb.changeCount != pasteboardCount else { return }
        pasteboardCount = pb.changeCount
        guard let text = pb.string(forType: .string) else { return }
        #else
        guard UIApplication.shared.applicationState == .active else { return }
        let pb = UIPasteboard.general
        guard pb.changeCount != pasteboardCount else { return }
        pasteboardCount = pb.changeCount
        guard pb.hasStrings, let text = pb.string else { return }
        #endif
        if let push = setRemoteClipboard {
            pushing += 1
            push(text) { [weak self] in
                DispatchQueue.main.async {
                    guard let self else { return }
                    self.pushing -= 1
                    if self.pushing == 0 { self.releaseHeld() }
                }
            }
        } else {
            session?.setClipboard(text: text)
        }
    }

    private func releaseHeld() {
        guard let keys = held else { return }
        held = nil
        for k in keys { process(k.hid, text: k.text, down: k.down) }
    }

    private var redrawQueued = false
    private func redraw() {
        lock.lock(); let queued = redrawQueued; redrawQueued = true; lock.unlock()
        if queued { return }
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            self.lock.lock(); self.redrawQueued = false; self.lock.unlock()
            #if os(macOS)
            self.view?.needsDisplay = true
            #else
            self.view?.setNeedsDisplay()
            #endif
        }
    }

    // MARK: keyboard

    /// Linux desktops: the Mac's Command key works as Control (Cmd+C copies, Cmd+V
    /// pastes, as on the Mac); Command pressed on its own is the Super key (GNOME's
    /// Activities). Macs get Command as Command.
    var commandIsControl = false
    private var commandDown = false
    private var commandUsed = false
    private var controlDown = false

    /// Every key from the keyboard goes through here (HID usage page 7).
    func key(_ hid: UInt16, text: String?, down: Bool) {
        if held != nil { held!.append((hid, text, down)); return }
        let shortcut = commandDown || controlDown
        if down && hid == 0x19 && shortcut {
            // Paste: make sure the remote clipboard has what was just copied here first.
            sendClipboardIfChanged()
            if pushing > 0 {
                held = [(hid, text, down)]
                holdId += 1
                let id = holdId
                DispatchQueue.main.asyncAfter(deadline: .now() + 3) { [weak self] in
                    if self?.holdId == id { self?.releaseHeld() }
                }
                return
            }
        }
        process(hid, text: text, down: down)
        // Copy or cut on a Mac: bring its clipboard here once it has changed.
        if down && (hid == 0x06 || hid == 0x1B) && commandDown, let read = readRemoteClipboard {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { read() }
        }
    }

    private func process(_ hid: UInt16, text: String?, down: Bool) {
        let isCommand = hid == 0xE3 || hid == 0xE7
        if isCommand {
            commandDown = down
            if commandIsControl {
                if down {
                    commandUsed = false
                } else if commandUsed {
                    session?.key(hidUsage: 0xE0, text: nil, down: false)
                } else {
                    chord([0xE3])
                }
                return
            }
        }
        if hid == 0xE0 || hid == 0xE4 { controlDown = down }
        if commandIsControl && commandDown && down && !isCommand && !commandUsed {
            session?.key(hidUsage: 0xE0, text: nil, down: true)
            commandUsed = true
        }
        session?.key(hidUsage: hid, text: text, down: down)
    }

    /// Types text that has no key of its own (one character at a time).
    func typeText(_ text: String) { session?.typeText(text: text) }

    /// Presses the keys in order and lets go in reverse (a shortcut such as Ctrl+Left).
    func chord(_ keys: [UInt16]) {
        for k in keys { session?.key(hidUsage: k, text: nil, down: true) }
        for k in keys.reversed() { session?.key(hidUsage: k, text: nil, down: false) }
    }

    // MARK: geometry

    /// Where the remote picture sits inside a view of `size` (points), aspect-fit.
    func fitRect(in size: CGSize) -> CGRect {
        guard remoteSize.width > 0, remoteSize.height > 0, size.width > 0, size.height > 0 else { return .zero }
        let s = min(size.width / remoteSize.width, size.height / remoteSize.height)
        let w = remoteSize.width * s, h = remoteSize.height * s
        return CGRect(x: (size.width - w) / 2, y: (size.height - h) / 2, width: w, height: h)
    }

    /// View point (origin top-left) → remote pixel.
    func remotePoint(_ p: CGPoint, in size: CGSize) -> (UInt16, UInt16) {
        let r = fitRect(in: size)
        guard r.width > 0 else { return (0, 0) }
        let x = ((p.x - r.minX) / r.width * remoteSize.width).rounded(.down)
        let y = ((p.y - r.minY) / r.height * remoteSize.height).rounded(.down)
        return (UInt16(max(0, min(x, remoteSize.width - 1))), UInt16(max(0, min(y, remoteSize.height - 1))))
    }

    func pointer(at p: CGPoint, in size: CGSize) {
        let (x, y) = remotePoint(p, in: size)
        session?.pointer(x: x, y: y, buttons: buttons)
    }

    func scroll(at p: CGPoint, in size: CGSize, bit: UInt8, times: Int) {
        let (x, y) = remotePoint(p, in: size)
        for _ in 0..<max(1, min(times, 10)) {
            session?.pointer(x: x, y: y, buttons: buttons | bit)
            session?.pointer(x: x, y: y, buttons: buttons)
        }
    }

    // MARK: Metal

    private func makePipeline() -> MTLRenderPipelineState {
        let src = """
        #include <metal_stdlib>
        using namespace metal;
        struct V { float4 pos [[position]]; float2 uv; };
        vertex V vmain(uint vid [[vertex_id]], constant float4 &r [[buffer(0)]]) {
            float2 q = float2(vid & 1, vid >> 1);
            V o; o.pos = float4(r.x + q.x * r.z, r.y + q.y * r.w, 0, 1); o.uv = float2(q.x, 1 - q.y); return o;
        }
        fragment float4 fmain(V in [[stage_in]], texture2d<float> t [[texture(0)]]) {
            constexpr sampler s(filter::linear);
            return float4(t.sample(s, in.uv).rgb, 1);
        }
        """
        let lib = try! device.makeLibrary(source: src, options: nil)
        let d = MTLRenderPipelineDescriptor()
        d.vertexFunction = lib.makeFunction(name: "vmain")
        d.fragmentFunction = lib.makeFunction(name: "fmain")
        d.colorAttachments[0].pixelFormat = .bgra8Unorm
        return try! device.makeRenderPipelineState(descriptor: d)
    }

    func configure(_ v: MTKView) {
        v.device = device
        v.colorPixelFormat = .bgra8Unorm
        v.clearColor = MTLClearColor(red: 0.08, green: 0.08, blue: 0.09, alpha: 1)
        v.isPaused = true
        v.enableSetNeedsDisplay = true
        v.delegate = self
        view = v
    }

    func mtkView(_ view: MTKView, drawableSizeWillChange size: CGSize) {}

    func draw(in view: MTKView) {
        guard let pass = view.currentRenderPassDescriptor, let drawable = view.currentDrawable,
              let cb = queue.makeCommandBuffer(), let enc = cb.makeRenderCommandEncoder(descriptor: pass) else { return }
        lock.lock(); let tex = texture; lock.unlock()
        if let tex {
            let ds = view.drawableSize
            let fit = fitRect(in: ds)
            // NDC rect: x0, y0 (bottom), width, height.
            var r = SIMD4<Float>(Float(fit.minX / ds.width * 2 - 1), Float(1 - fit.maxY / ds.height * 2),
                                 Float(fit.width / ds.width * 2), Float(fit.height / ds.height * 2))
            enc.setRenderPipelineState(pipeline)
            enc.setVertexBytes(&r, length: MemoryLayout<SIMD4<Float>>.size, index: 0)
            enc.setFragmentTexture(tex, index: 0)
            enc.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
        }
        enc.endEncoding()
        cb.present(drawable)
        cb.commit()
    }
}

// MARK: - macOS input

/// Whether a session's view was the shown one at the last update.
final class ActiveState { var wasActive = true }

#if os(macOS)
final class DesktopMTKView: MTKView {
    weak var controller: DesktopController?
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
        controller?.pointer(at: convert(e.locationInWindow, from: nil), in: bounds.size)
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
            controller?.scroll(at: p, in: bounds.size, bit: scrollY > 0 ? Buttons.wheelUp : Buttons.wheelDown, times: 1)
            scrollY -= scrollY > 0 ? step : -step
        }
        while abs(scrollX) >= step {
            controller?.scroll(at: p, in: bounds.size, bit: scrollX > 0 ? Buttons.wheelLeft : Buttons.wheelRight, times: 1)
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

// MARK: - iOS / iPadOS input

#else
final class DesktopMTKView: MTKView, UIKeyInput, UIDropInteractionDelegate {
    weak var controller: DesktopController?
    private var lastTouch = CGPoint.zero

    override var canBecomeFirstResponder: Bool { true }

    func setUp() {
        isMultipleTouchEnabled = true
        let twoFingerTap = UITapGestureRecognizer(target: self, action: #selector(rightClick(_:)))
        twoFingerTap.numberOfTouchesRequired = 2
        addGestureRecognizer(twoFingerTap)
        let twoFingerPan = UIPanGestureRecognizer(target: self, action: #selector(scroll(_:)))
        twoFingerPan.minimumNumberOfTouches = 2
        twoFingerPan.allowedScrollTypesMask = .all
        addGestureRecognizer(twoFingerPan)
        addGestureRecognizer(UIHoverGestureRecognizer(target: self, action: #selector(hover(_:))))
        addInteraction(UIDropInteraction(delegate: self))
    }

    // Files dropped from Files or another app (iPad) are uploaded to the remote machine.
    func dropInteraction(_ i: UIDropInteraction, canHandle session: UIDropSession) -> Bool {
        session.hasItemsConforming(toTypeIdentifiers: [UTType.item.identifier])
    }
    func dropInteraction(_ i: UIDropInteraction, sessionDidEnter session: UIDropSession) { controller?.onDropTargeted?(true) }
    func dropInteraction(_ i: UIDropInteraction, sessionDidExit session: UIDropSession) { controller?.onDropTargeted?(false) }
    func dropInteraction(_ i: UIDropInteraction, sessionDidUpdate session: UIDropSession) -> UIDropProposal {
        UIDropProposal(operation: .copy)
    }
    func dropInteraction(_ i: UIDropInteraction, performDrop session: UIDropSession) {
        controller?.onDropTargeted?(false)
        // The system's copies vanish when the handler returns: copy each into our own temporary folder.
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
            if urls.isEmpty { try? FileManager.default.removeItem(at: dir) } else { self?.controller?.onDropFiles?(urls, true) }
        }
    }

    // One finger (or a trackpad/mouse click): left button at that spot.
    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        guard event?.allTouches?.count == 1, let t = touches.first, let c = controller else { return }
        lastTouch = t.location(in: self)
        let right = event?.buttonMask.contains(.secondary) ?? false
        c.buttons |= right ? Buttons.right : Buttons.left
        c.pointer(at: lastTouch, in: bounds.size)
    }
    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        guard event?.allTouches?.count == 1, let t = touches.first else { return }
        lastTouch = t.location(in: self)
        controller?.pointer(at: lastTouch, in: bounds.size)
    }
    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
        guard let c = controller, c.buttons & (Buttons.left | Buttons.right) != 0 else { return }
        c.buttons &= ~(Buttons.left | Buttons.right)
        c.pointer(at: touches.first?.location(in: self) ?? lastTouch, in: bounds.size)
    }
    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) { touchesEnded(touches, with: event) }

    @objc private func rightClick(_ g: UITapGestureRecognizer) {
        guard let c = controller else { return }
        let p = g.location(in: self)
        c.buttons = Buttons.right; c.pointer(at: p, in: bounds.size)
        c.buttons = 0; c.pointer(at: p, in: bounds.size)
    }
    private var scrollAcc = CGPoint.zero
    @objc private func scroll(_ g: UIPanGestureRecognizer) {
        let d = g.translation(in: self); g.setTranslation(.zero, in: self)
        scrollAcc.x += d.x; scrollAcc.y += d.y
        let p = g.location(in: self)
        while abs(scrollAcc.y) >= 20 {
            controller?.scroll(at: p, in: bounds.size, bit: scrollAcc.y > 0 ? Buttons.wheelUp : Buttons.wheelDown, times: 1)
            scrollAcc.y -= scrollAcc.y > 0 ? 20 : -20
        }
        while abs(scrollAcc.x) >= 20 {
            controller?.scroll(at: p, in: bounds.size, bit: scrollAcc.x > 0 ? Buttons.wheelLeft : Buttons.wheelRight, times: 1)
            scrollAcc.x -= scrollAcc.x > 0 ? 20 : -20
        }
    }
    @objc private func hover(_ g: UIHoverGestureRecognizer) {
        controller?.pointer(at: g.location(in: self), in: bounds.size)
    }

    // Hardware keyboards: UIKey gives HID usages directly.
    override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        var handled = false
        for p in presses {
            guard let k = p.key else { continue }
            let typed = k.modifierFlags.intersection([.command, .control]).isEmpty ? k.characters : nil
            controller?.key(UInt16(k.keyCode.rawValue), text: typed, down: true)
            handled = true
        }
        if !handled { super.pressesBegan(presses, with: event) }
    }
    override func pressesEnded(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        var handled = false
        for p in presses {
            guard let k = p.key else { continue }
            controller?.key(UInt16(k.keyCode.rawValue), text: nil, down: false)
            handled = true
        }
        if !handled { super.pressesEnded(presses, with: event) }
    }

    // On-screen keyboard.
    var hasText: Bool { true }
    func insertText(_ text: String) {
        if text == "\n" {
            controller?.session?.key(hidUsage: 0x28, text: nil, down: true)
            controller?.session?.key(hidUsage: 0x28, text: nil, down: false)
        } else {
            controller?.session?.typeText(text: text)
        }
    }
    func deleteBackward() {
        controller?.session?.key(hidUsage: 0x2A, text: nil, down: true)
        controller?.session?.key(hidUsage: 0x2A, text: nil, down: false)
    }
    var autocorrectionType: UITextAutocorrectionType { get { .no } set {} }
    var autocapitalizationType: UITextAutocapitalizationType { get { .none } set {} }
}

struct DesktopHostView: UIViewRepresentable {
    let controller: DesktopController
    var active = true
    func makeUIView(context: Context) -> DesktopMTKView {
        let v = DesktopMTKView(frame: .zero)
        v.controller = controller
        controller.configure(v)
        v.setUp()
        return v
    }
    func makeCoordinator() -> ActiveState { ActiveState() }
    func updateUIView(_ v: DesktopMTKView, context: Context) {
        v.isHidden = !active
        if !active && context.coordinator.wasActive { _ = v.resignFirstResponder() }
        context.coordinator.wasActive = active
    }
}
#endif
