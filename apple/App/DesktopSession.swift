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
    /// A Mac's displays and the one shown (nil: all), on the main thread.
    var onDisplays: (([RemoteDisplay], UInt32?) -> Void)?
    /// Cmd+Option+← / → over the picture: show the previous / next display.
    var onSwitchDisplay: ((Int) -> Void)?
    /// The session's own view (keyboard focus on iPad); Separate Windows adds more.
    weak var view: MTKView?
    private let views = NSHashTable<MTKView>.weakObjects()
    /// Pixels shown by the session's own view (Separate Windows on Mac, zoom on
    /// iOS). Other windows carry their own crop. Nil shows the whole desktop.
    var primaryCrop: CGRect? { didSet { redraw() } }
    #if os(iOS)
    /// Belongs to the session even when SwiftUI replaces the Metal view.
    var viewport = DesktopViewport()
    var onPinchFinished: (() -> Void)?
    #else
    let zoom = MacDesktopZoom()
    #endif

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
        // The iPhone's pointer is placed from the picture's size.
        DispatchQueue.main.async { [weak self] in
            for v in self?.views.allObjects ?? [] {
                #if os(iOS)
                v.setNeedsLayout()
                #endif
            }
        }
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

    func displays(displays: [RemoteDisplay], shown: UInt32?) {
        DispatchQueue.main.async { [weak self] in self?.onDisplays?(displays, shown) }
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
            for v in self.views.allObjects {
                #if os(macOS)
                v.needsDisplay = true
                #else
                v.setNeedsDisplay()
                #endif
            }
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

    /// The part of the remote picture (pixels) a view shows: its own (a Separate
    /// Windows window), else `primaryCrop`, else all of it.
    func baseCrop(for v: AnyObject?) -> CGRect {
        let full = CGRect(origin: .zero, size: remoteSize)
        var c = primaryCrop
        #if os(macOS)
        if let m = v as? DesktopMTKView, m.ownCrop != nil { c = m.ownCrop }
        #endif
        guard let c else { return full }
        let r = c.intersection(full)
        return r.isNull || r.isEmpty ? full : r
    }

    func crop(for v: AnyObject?) -> CGRect {
        let base = baseCrop(for: v)
        #if os(macOS)
        if let m = v as? DesktopMTKView {
            return m.zoom.viewport.crop(in: m.bounds.size, within: base)
        }
        #endif
        return base
    }

    /// Where the remote picture (or the `crop` of it) sits inside a view of `size`, aspect-fit.
    func fitRect(in size: CGSize, crop: CGRect) -> CGRect {
        guard crop.width > 0, crop.height > 0, size.width > 0, size.height > 0 else { return .zero }
        let s = min(size.width / crop.width, size.height / crop.height)
        let w = crop.width * s, h = crop.height * s
        return CGRect(x: (size.width - w) / 2, y: (size.height - h) / 2, width: w, height: h)
    }

    /// View point (origin top-left) → remote pixel.
    func remotePoint(_ p: CGPoint, in size: CGSize, from v: AnyObject?) -> (UInt16, UInt16) {
        let c = crop(for: v)
        let r = fitRect(in: size, crop: c)
        guard r.width > 0 else { return (0, 0) }
        let x = (c.minX + (p.x - r.minX) / r.width * c.width).rounded(.down)
        let y = (c.minY + (p.y - r.minY) / r.height * c.height).rounded(.down)
        return (UInt16(max(c.minX, min(x, c.maxX - 1))), UInt16(max(c.minY, min(y, c.maxY - 1))))
    }

    /// Remote pixel → view point (origin top-left).
    func viewPoint(_ p: CGPoint, in size: CGSize, from v: AnyObject? = nil) -> CGPoint {
        let c = crop(for: v)
        let r = fitRect(in: size, crop: c)
        guard c.width > 0, c.height > 0 else { return .zero }
        return CGPoint(x: r.minX + (p.x - c.minX) / c.width * r.width, y: r.minY + (p.y - c.minY) / c.height * r.height)
    }

    /// Remote pixels for one view point, as the picture is shown.
    func pixelsPerPoint(in size: CGSize, from v: AnyObject? = nil) -> CGFloat {
        let c = crop(for: v)
        let r = fitRect(in: size, crop: c)
        return r.width > 0 ? c.width / r.width : 1
    }

    /// Keeps a remote pixel inside the picture (or the part a view shows).
    func clamp(_ p: CGPoint, from v: AnyObject? = nil) -> CGPoint {
        let c = crop(for: v)
        guard c.width > 0 else { return p }
        return CGPoint(x: max(c.minX, min(p.x, c.maxX - 1)), y: max(c.minY, min(p.y, c.maxY - 1)))
    }

    /// The pointer to a remote pixel (trackpad mode), with the buttons held.
    func pointer(remote p: CGPoint, bit: UInt8 = 0) {
        session?.pointer(x: UInt16(max(0, p.x.rounded(.down))), y: UInt16(max(0, p.y.rounded(.down))), buttons: buttons | bit)
    }

    func pointer(at p: CGPoint, in size: CGSize, from v: AnyObject? = nil) {
        let (x, y) = remotePoint(p, in: size, from: v)
        session?.pointer(x: x, y: y, buttons: buttons)
    }

    func scroll(at p: CGPoint, in size: CGSize, bit: UInt8, times: Int, from v: AnyObject? = nil) {
        let (x, y) = remotePoint(p, in: size, from: v)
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
        vertex V vmain(uint vid [[vertex_id]], constant float4 &r [[buffer(0)]], constant float4 &u [[buffer(1)]]) {
            float2 q = float2(vid & 1, vid >> 1);
            V o; o.pos = float4(r.x + q.x * r.z, r.y + q.y * r.w, 0, 1);
            o.uv = float2(u.x + q.x * u.z, u.y + (1 - q.y) * u.w); return o;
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

    /// `primary`: the session's own view (not a Separate Windows window).
    func configure(_ v: MTKView, primary: Bool = true) {
        v.device = device
        v.colorPixelFormat = .bgra8Unorm
        v.clearColor = MTLClearColor(red: 0.08, green: 0.08, blue: 0.09, alpha: 1)
        v.isPaused = true
        v.enableSetNeedsDisplay = true
        v.delegate = self
        views.add(v)
        if primary { view = v }
    }

    func mtkView(_ view: MTKView, drawableSizeWillChange size: CGSize) {}

    func draw(in view: MTKView) {
        guard let pass = view.currentRenderPassDescriptor, let drawable = view.currentDrawable,
              let cb = queue.makeCommandBuffer(), let enc = cb.makeRenderCommandEncoder(descriptor: pass) else { return }
        lock.lock(); let tex = texture; lock.unlock()
        if let tex {
            let ds = view.drawableSize
            let c = crop(for: view)
            let fit = fitRect(in: ds, crop: c)
            let (tw, th) = (CGFloat(tex.width), CGFloat(tex.height))
            var u = SIMD4<Float>(Float(c.minX / tw), Float(c.minY / th), Float(c.width / tw), Float(c.height / th))
            // NDC rect: x0, y0 (bottom), width, height.
            var r = SIMD4<Float>(Float(fit.minX / ds.width * 2 - 1), Float(1 - fit.maxY / ds.height * 2),
                                 Float(fit.width / ds.width * 2), Float(fit.height / ds.height * 2))
            enc.setRenderPipelineState(pipeline)
            enc.setVertexBytes(&r, length: MemoryLayout<SIMD4<Float>>.size, index: 0)
            enc.setVertexBytes(&u, length: MemoryLayout<SIMD4<Float>>.size, index: 1)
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
    /// A Separate Windows window: the part of the remote picture (pixels) it shows.
    var ownCrop: CGRect?
    private var tracking: NSTrackingArea?
    private let separateZoom = MacDesktopZoom()
    var zoom: MacDesktopZoom {
        if ownCrop == nil, let controller { return controller.zoom }
        return separateZoom
    }

    func changeZoom(_ factor: CGFloat, at p: CGPoint, move: CGPoint = .zero) {
        guard let c = controller, c.buttons == 0 else { return }
        let end = CGPoint(x: p.x + move.x, y: p.y + move.y)
        zoom.viewport.adjust(by: factor, from: p, to: end, in: bounds.size, remote: c.baseCrop(for: self).size)
        needsDisplay = true
    }

    override func magnify(with event: NSEvent) {
        guard controller?.buttons == 0 else { return }
        if ownCrop == nil { zoom.editing = true }
        changeZoom(max(0.01, 1 + event.magnification), at: convert(event.locationInWindow, from: nil))
    }

    override func smartMagnify(with event: NSEvent) {
        changeZoom(zoom.viewport.scale > 1 ? 1 / zoom.viewport.scale : 2, at: convert(event.locationInWindow, from: nil))
        zoom.editing = ownCrop == nil && zoom.viewport.scale > 1
    }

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
        guard !zoom.editing else { return }
        controller?.pointer(at: convert(e.locationInWindow, from: nil), in: bounds.size, from: self)
    }
    private func press(_ bit: UInt8, _ down: Bool, _ e: NSEvent) {
        guard let c = controller, !zoom.editing else { return }
        if down { c.buttons |= bit } else { c.buttons &= ~bit }
        send(e)
    }

    override func mouseMoved(with e: NSEvent) { send(e) }
    override func mouseDragged(with e: NSEvent) {
        if zoom.editing {
            changeZoom(1, at: .zero, move: CGPoint(x: e.deltaX, y: e.deltaY))
        } else { send(e) }
    }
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
        if e.modifierFlags.contains(.control) {
            changeZoom(pow(1.01, e.scrollingDeltaY * (e.hasPreciseScrollingDeltas ? 1 : 10)), at: p)
            return
        }
        if zoom.editing || (ownCrop != nil && zoom.viewport.scale > 1 && e.modifierFlags.contains(.option)) {
            let scale: CGFloat = e.hasPreciseScrollingDeltas ? 1 : 32
            changeZoom(1, at: p, move: CGPoint(x: e.scrollingDeltaX * scale, y: e.scrollingDeltaY * scale))
            return
        }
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

// MARK: - iOS / iPadOS input

#else
/// Two-finger scrolling as on a trackpad. VNC and RDP only have wheel clicks, and a
/// Mac moves its content just a little for each one, so: many clicks per point of
/// finger travel, more per point the faster the fingers go, and after a flick the
/// content keeps gliding and slows down as an iOS scroll view does.
@MainActor final class WheelScroller {
    /// Finger travel (points) per wheel click, at slow speeds.
    static let step: CGFloat = 3
    private let send: (UInt8) -> Void
    private var acc = CGPoint.zero
    private var glide = CGPoint.zero
    private var link: CADisplayLink?
    private var last: CFTimeInterval = 0

    init(send: @escaping (UInt8) -> Void) { self.send = send }

    func begin() { stop(); acc = .zero }

    func move(by d: CGPoint, velocity v: CGPoint) { feed(d, speed: hypot(v.x, v.y)) }

    func end(velocity v: CGPoint) {
        guard hypot(v.x, v.y) > 250 else { return }
        glide = v
        last = CACurrentMediaTime()
        let l = CADisplayLink(target: self, selector: #selector(tick(_:)))
        l.add(to: .main, forMode: .common)
        link = l
    }

    func stop() { link?.invalidate(); link = nil; glide = .zero }

    @objc private func tick(_ l: CADisplayLink) {
        let now = CACurrentMediaTime(), dt = min(now - last, 0.05)
        last = now
        // UIScrollView's normal deceleration: 0.998 a millisecond.
        let k = pow(0.998, dt * 1000)
        glide.x *= k; glide.y *= k
        let speed = hypot(glide.x, glide.y)
        if speed < 60 { stop(); return }
        feed(CGPoint(x: glide.x * dt, y: glide.y * dt), speed: speed)
    }

    private func feed(_ d: CGPoint, speed: CGFloat) {
        let gain = 1 + min(speed / 800, 3)
        acc.x += d.x * gain; acc.y += d.y * gain
        // Mostly one direction at a time, as a trackpad's scrolling locks to an axis.
        if abs(acc.y) > abs(acc.x) * 2 { acc.x = 0 } else if abs(acc.x) > abs(acc.y) * 2 { acc.y = 0 }
        var sent = 0
        while abs(acc.y) >= Self.step, sent < 60 {
            send(acc.y > 0 ? Buttons.wheelUp : Buttons.wheelDown)
            acc.y -= acc.y > 0 ? Self.step : -Self.step; sent += 1
        }
        while abs(acc.x) >= Self.step, sent < 60 {
            send(acc.x > 0 ? Buttons.wheelLeft : Buttons.wheelRight)
            acc.x -= acc.x > 0 ? Self.step : -Self.step; sent += 1
        }
        if sent == 60 { acc = .zero }
    }
}

final class DesktopMTKView: MTKView, UIKeyInput {
    private let drop = FileDrop()
    weak var controller: DesktopController?
    private var lastTouch = CGPoint.zero

    /// The zoom surface takes over touch input. Stop a previous flick, and
    /// release a drag before disabling the trackpad for the duration.
    var adjustingZoom = false {
        didSet {
            guard oldValue != adjustingZoom else { return }
            if adjustingZoom {
                scroller.stop()
                if let c = controller, c.buttons != 0 {
                    c.buttons = 0
                    if trackpad, let p = currentCursor() { c.pointer(remote: p) }
                    else { c.pointer(at: lastTouch, in: bounds.size) }
                }
            }
            isUserInteractionEnabled = !adjustingZoom
            placeCursor()
        }
    }

    func adjustZoom(by factor: CGFloat, from start: CGPoint, to end: CGPoint) {
        guard let c = controller else { return }
        c.viewport.adjust(by: factor, from: start, to: end, in: bounds.size, remote: c.remoteSize)
        updateCrop()
    }

    func fitDesktop() {
        controller?.viewport = DesktopViewport()
        updateCrop()
    }

    private func updateCrop() {
        guard let c = controller else { return }
        let crop = c.viewport.crop(in: bounds.size, remote: c.remoteSize)
        if c.primaryCrop != crop { c.primaryCrop = crop }
    }

    override var canBecomeFirstResponder: Bool { true }

    /// iPhone: the screen works as a trackpad (move the pointer, tap to click) instead
    /// of touching the remote picture where the finger is; the picture is too small
    /// there to hit things with a finger.
    private var trackpad: Bool { UIDevice.current.userInterfaceIdiom == .phone }
    /// Trackpad mode: where the pointer is (remote pixels), drawn by us (a Mac doesn't
    /// draw its pointer into the picture it sends).
    private var cursor: CGPoint?
    private let cursorView = UIImageView(image: DesktopMTKView.arrow)

    func setUp() {
        isMultipleTouchEnabled = true
        if trackpad {
            setUpTrackpad()
            isAccessibilityElement = true
            accessibilityLabel = "Desktop picture"
            accessibilityHint = "Pinch to zoom or move one finger to control the pointer"
            accessibilityIdentifier = "Desktop picture"
            addGestureRecognizer(UIPinchGestureRecognizer(target: self, action: #selector(quickPinch(_:))))
        }
        let twoFingerTap = UITapGestureRecognizer(target: self, action: #selector(rightClick(_:)))
        twoFingerTap.numberOfTouchesRequired = 2
        addGestureRecognizer(twoFingerTap)
        let twoFingerPan = UIPanGestureRecognizer(target: self, action: #selector(scroll(_:)))
        twoFingerPan.minimumNumberOfTouches = 2
        twoFingerPan.allowedScrollTypesMask = .all
        addGestureRecognizer(twoFingerPan)
        addGestureRecognizer(UIHoverGestureRecognizer(target: self, action: #selector(hover(_:))))
        // Files dropped from Files or another app are uploaded to the remote machine.
        drop.targeted = { [weak self] t in self?.controller?.onDropTargeted?(t) }
        drop.dropped = { [weak self] urls in self?.controller?.onDropFiles?(urls, true) }
        addInteraction(UIDropInteraction(delegate: drop))
    }

    /// On the phone a pinch can begin directly on the trackpad. A parallel
    /// two-finger swipe still belongs to the scroll recognizer.
    @objc private func quickPinch(_ g: UIPinchGestureRecognizer) {
        switch g.state {
        case .began, .changed:
            scroller.stop()
            let p = g.location(in: self)
            adjustZoom(by: g.scale, from: p, to: p)
            g.scale = 1
            placeCursor()
        case .ended:
            if let controller, controller.viewport.scale > 1 { controller.onPinchFinished?() }
        default: break
        }
    }

    // One finger (or a trackpad/mouse click): left button at that spot.
    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        scroller.stop()
        guard event?.allTouches?.count == 1, let t = touches.first, let c = controller else { return }
        if trackpad && t.type != .indirectPointer { return }
        lastTouch = t.location(in: self)
        let right = event?.buttonMask.contains(.secondary) ?? false
        c.buttons |= right ? Buttons.right : Buttons.left
        c.pointer(at: lastTouch, in: bounds.size)
    }
    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        guard event?.allTouches?.count == 1, let t = touches.first else { return }
        if trackpad && t.type != .indirectPointer { return }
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
        if trackpad, let at = currentCursor() {
            c.pointer(remote: at, bit: Buttons.right)
            c.pointer(remote: at)
            return
        }
        let p = g.location(in: self)
        c.buttons = Buttons.right; c.pointer(at: p, in: bounds.size)
        c.buttons = 0; c.pointer(at: p, in: bounds.size)
    }
    private lazy var scroller = WheelScroller { [weak self] bit in self?.wheel(bit) }
    /// Where a scroll goes when there's no pointer of ours (direct touch): the fingers.
    private var scrollSpot = CGPoint.zero
    @objc private func scroll(_ g: UIPanGestureRecognizer) {
        switch g.state {
        case .began:
            scrollSpot = g.location(in: self)
            scroller.begin()
        case .changed:
            let d = g.translation(in: self); g.setTranslation(.zero, in: self)
            scroller.move(by: d, velocity: g.velocity(in: self))
        case .ended:
            scroller.end(velocity: g.velocity(in: self))
        default:
            scroller.stop()
        }
    }
    /// One wheel click, where the pointer is (trackpad mode) or under the fingers.
    private func wheel(_ bit: UInt8) {
        guard let c = controller else { return }
        if trackpad, let at = currentCursor() {
            c.pointer(remote: at, bit: bit)
            c.pointer(remote: at)
        } else {
            c.scroll(at: scrollSpot, in: bounds.size, bit: bit, times: 1)
        }
    }
    @objc private func hover(_ g: UIHoverGestureRecognizer) {
        controller?.pointer(at: g.location(in: self), in: bounds.size)
    }

    // MARK: trackpad mode (iPhone)

    private func setUpTrackpad() {
        let move = UIPanGestureRecognizer(target: self, action: #selector(movePointer(_:)))
        move.maximumNumberOfTouches = 1
        addGestureRecognizer(move)
        let tap = UITapGestureRecognizer(target: self, action: #selector(tapClick(_:)))
        addGestureRecognizer(tap)
        let hold = UILongPressGestureRecognizer(target: self, action: #selector(holdDrag(_:)))
        hold.minimumPressDuration = 0.35
        addGestureRecognizer(hold)
        cursorView.isUserInteractionEnabled = false
        cursorView.isHidden = true
        addSubview(cursorView)
    }

    /// The pointer, put in the middle of the picture the first time.
    private func currentCursor() -> CGPoint? {
        guard let c = controller, c.remoteSize.width > 0 else { return nil }
        if cursor == nil {
            let r = c.crop(for: self)
            cursor = CGPoint(x: r.midX, y: r.midY)
        }
        cursor = c.clamp(cursor!, from: self)
        return cursor
    }

    /// Moves the pointer by a finger movement (view points), faster for fast swipes.
    private func move(by d: CGPoint, speed: CGFloat) {
        guard let c = controller, var p = currentCursor() else { return }
        let gain = c.pixelsPerPoint(in: bounds.size, from: self) * (1 + min(speed / 800, 2))
        p.x += d.x * gain
        p.y += d.y * gain
        cursor = c.clamp(p, from: self)
        c.pointer(remote: cursor!)
        placeCursor()
    }

    @objc private func movePointer(_ g: UIPanGestureRecognizer) {
        let d = g.translation(in: self); g.setTranslation(.zero, in: self)
        let v = g.velocity(in: self)
        move(by: d, speed: (v.x * v.x + v.y * v.y).squareRoot())
    }

    @objc private func tapClick(_ g: UITapGestureRecognizer) {
        guard let c = controller, let at = currentCursor() else { return }
        c.pointer(remote: at, bit: Buttons.left)
        c.pointer(remote: at)
        placeCursor()
    }

    /// Touch and hold, then move: drag with the button held; lifting lets go.
    private var holdAt = CGPoint.zero
    @objc private func holdDrag(_ g: UILongPressGestureRecognizer) {
        guard let c = controller, let at = currentCursor() else { return }
        let p = g.location(in: self)
        switch g.state {
        case .began:
            holdAt = p
            c.buttons |= Buttons.left
            c.pointer(remote: at)
            UIImpactFeedbackGenerator(style: .light).impactOccurred()
        case .changed:
            move(by: CGPoint(x: p.x - holdAt.x, y: p.y - holdAt.y), speed: 0)
            holdAt = p
        default:
            c.buttons &= ~Buttons.left
            c.pointer(remote: currentCursor() ?? at)
        }
    }

    private func placeCursor() {
        guard trackpad, !adjustingZoom, let c = controller else { cursorView.isHidden = true; return }
        // If the previous pointer is off screen, start in the visible area.
        // The remote machine only receives its position on the next input.
        if let cursor, !c.crop(for: self).contains(cursor) { self.cursor = nil }
        guard let p = currentCursor() else { cursorView.isHidden = true; return }
        let v = c.viewPoint(p, in: bounds.size, from: self)
        cursorView.isHidden = false
        cursorView.frame.origin = CGPoint(x: v.x - 1, y: v.y - 1)
        bringSubviewToFront(cursorView)
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        updateCrop()
        if trackpad { placeCursor() }
    }

    /// The Mac's arrow pointer: black with a white edge, tip at the top left.
    static let arrow: UIImage = {
        let pts: [CGPoint] = [(0, 0), (0, 16), (4, 12.5), (6.8, 18.6), (9.2, 17.6), (6.5, 11.6), (11.5, 11.6)].map { CGPoint(x: $0.0 + 1.5, y: $0.1 + 1.5) }
        return UIGraphicsImageRenderer(size: CGSize(width: 15, height: 22)).image { ctx in
            let path = UIBezierPath()
            path.move(to: pts[0])
            for p in pts.dropFirst() { path.addLine(to: p) }
            path.close()
            path.lineJoinStyle = .round
            path.lineWidth = 1.5
            UIColor.white.setStroke()
            UIColor.black.setFill()
            path.stroke()
            path.fill()
        }
    }()

    // Hardware keyboards: UIKey gives HID usages directly.
    override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        var handled = false
        for p in presses {
            guard let k = p.key else { continue }
            // Cmd+Option+← / →: switch between a Mac's displays.
            if k.modifierFlags.contains([.command, .alternate]), k.keyCode == .keyboardLeftArrow || k.keyCode == .keyboardRightArrow,
               let f = controller?.onSwitchDisplay {
                f(k.keyCode == .keyboardLeftArrow ? -1 : 1)
                handled = true
                continue
            }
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
    var adjustingZoom = false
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
        v.adjustingZoom = adjustingZoom
        if !active && context.coordinator.wasActive { _ = v.resignFirstResponder() }
        context.coordinator.wasActive = active
    }
}
#endif
