#if os(iOS)
import MetalKit
import UniformTypeIdentifiers
import SwiftUI

// MARK: - iOS / iPadOS input and views (UIKit)

/// Two-finger scrolling as on a trackpad. VNC and RDP only have wheel clicks, and a
/// Mac moves its content just a little for each one, so: many clicks per point of
/// finger travel, more per point the faster the fingers go, and after a flick the
/// content keeps gliding and slows down as an iOS scroll view does.
@MainActor final class WheelScroller {
    private let send: (UInt8) -> Void
    private var acc = WheelAccumulator()
    private var glide = CGPoint.zero
    private var link: CADisplayLink?
    private var last: CFTimeInterval = 0

    init(send: @escaping (UInt8) -> Void) { self.send = send }

    func begin() { stop(); acc = WheelAccumulator() }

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
        for bit in acc.feed(d, speed: speed) { send(bit) }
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
        if trackpad { setUpTrackpad() }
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
        if cursor == nil { cursor = TrackpadPointer.start(in: c.crop(for: self)) }
        cursor = c.clamp(cursor!, from: self)
        return cursor
    }

    /// Moves the pointer by a finger movement (view points), faster for fast swipes.
    private func move(by d: CGPoint, speed: CGFloat) {
        guard let c = controller, let p = currentCursor() else { return }
        cursor = TrackpadPointer.moved(p, by: d, speed: speed, in: bounds.size, crop: c.crop(for: self))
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
