import MetalKit
import UniformTypeIdentifiers
import SwiftUI

/// Coordinates a remote desktop session (input, keyboard, clipboard, and
/// `DesktopOutput` callbacks), delegating Metal rendering to `MetalSurfaceRenderer`
/// and coordinate geometry to `DesktopViewport`.
final class DesktopController: DesktopOutput, @unchecked Sendable {
    let renderer: MetalSurfaceRenderer
    var session: Desktop?
    var onClosed: ((DisconnectReason) -> Void)?
    /// Files dropped on the remote picture (main thread). `temporary`: our own copies, delete after use.
    var onDropFiles: ((_ urls: [URL], _ temporary: Bool) -> Void)?
    /// A drag with files is over the picture (true) or has left it (false).
    var onDropTargeted: ((Bool) -> Void)?
    /// A Mac's displays and the one shown (nil: all), on the main thread.
    var onDisplays: (([RemoteDisplay], UInt32?) -> Void)?
    /// Cmd+Option+← / → over the picture: show the previous / next display.
    var onSwitchDisplay: ((Int) -> Void)?
    /// The session's own view (keyboard focus on iPad); Separate Windows adds more.
    var view: MTKView? { renderer.primaryView }
    /// Pixels shown by the session's own view (Separate Windows on Mac, zoom on
    /// iOS). Other windows carry their own crop. Nil shows the whole desktop.
    var primaryCrop: CGRect? {
        get { renderer.primaryCrop }
        set { renderer.primaryCrop = newValue }
    }
    #if os(iOS)
    /// Belongs to the session even when SwiftUI replaces the Metal view.
    var viewport = DesktopViewport()
    #endif

    var remoteSize: CGSize { renderer.remoteSize }
    var buttons: UInt8 = 0

    init(renderer: MetalSurfaceRenderer = MetalSurfaceRenderer()) {
        self.renderer = renderer
    }

    // MARK: DesktopOutput (background thread)

    func resized(width: UInt32, height: UInt32) {
        renderer.resized(width: width, height: height)
    }

    func frame(x: UInt32, y: UInt32, w: UInt32, h: UInt32, bgra: Data) {
        renderer.frame(x: x, y: y, w: w, h: h, bgra: bgra)
    }

    func frameInPlace(x: UInt32, y: UInt32, w: UInt32, h: UInt32, address: UInt64, stride: UInt32) {
        renderer.frameInPlace(x: x, y: y, w: w, h: h, address: address, stride: stride)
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

    func closed(reason: DisconnectReason) {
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
    func crop(for v: AnyObject?) -> CGRect {
        renderer.effectiveCrop(for: v)
    }

    /// Where the remote picture (or the `crop` of it) sits inside a view of `size`, aspect-fit.
    func fitRect(in size: CGSize, crop: CGRect) -> CGRect {
        DesktopViewport.fitRect(in: size, crop: crop)
    }

    /// View point (origin top-left) → remote pixel.
    func remotePoint(_ p: CGPoint, in size: CGSize, from v: AnyObject?) -> (UInt16, UInt16) {
        DesktopViewport.remotePoint(p, in: size, crop: crop(for: v))
    }

    /// Remote pixel → view point (origin top-left).
    func viewPoint(_ p: CGPoint, in size: CGSize, from v: AnyObject? = nil) -> CGPoint {
        DesktopViewport.viewPoint(p, in: size, crop: crop(for: v))
    }

    /// Remote pixels for one view point, as the picture is shown.
    func pixelsPerPoint(in size: CGSize, from v: AnyObject? = nil) -> CGFloat {
        DesktopViewport.pixelsPerPoint(in: size, crop: crop(for: v))
    }

    /// Keeps a remote pixel inside the picture (or the part a view shows).
    func clamp(_ p: CGPoint, from v: AnyObject? = nil) -> CGPoint {
        DesktopViewport.clamp(p, to: crop(for: v))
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

    // MARK: View configuration

    /// `primary`: the session's own view (not a Separate Windows window).
    func configure(_ v: MTKView, primary: Bool = true) {
        renderer.configure(v, primary: primary)
    }
}

// MARK: - Shared view state

/// Whether a session's view was the shown one at the last update
/// (`DesktopHostView` and `TerminalHostView` on both platforms).
final class ActiveState { var wasActive = true }
