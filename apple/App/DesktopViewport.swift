import Foundation

/// A local crop of the original desktop texture. Store the centre as a fraction
/// so the same part of the picture stays in view on rotation or a remote resize.
struct DesktopViewport {
    static let maximumScale: CGFloat = 8
    private(set) var scale: CGFloat = 1
    private var center = CGPoint(x: 0.5, y: 0.5)

    /// Apply the viewport inside an individual display, including its origin.
    func crop(in view: CGSize, within display: CGRect) -> CGRect {
        guard let visible = crop(in: view, remote: display.size) else { return display }
        return visible.offsetBy(dx: display.minX, dy: display.minY)
    }

    /// The existing renderer aspect-fits this crop and uses it for input too.
    /// Leave an axis centred (with letterboxing) until the image fills it.
    func crop(in view: CGSize, remote: CGSize) -> CGRect? {
        guard scale > 1, view.width > 0, view.height > 0, remote.width > 0, remote.height > 0 else { return nil }
        let fit = min(view.width / remote.width, view.height / remote.height)
        let w = min(remote.width, view.width / (fit * scale))
        let h = min(remote.height, view.height / (fit * scale))
        return CGRect(x: max(0, min(center.x * remote.width - w / 2, remote.width - w)),
                      y: max(0, min(center.y * remote.height - h / 2, remote.height - h)),
                      width: w, height: h)
    }

    /// Keep the pixel under the fingers as they move apart, together or sideways.
    mutating func adjust(by factor: CGFloat, from start: CGPoint, to end: CGPoint, in view: CGSize, remote: CGSize) {
        guard view.width > 0, view.height > 0, remote.width > 0, remote.height > 0,
              start.x.isFinite, start.y.isFinite, end.x.isFinite, end.y.isFinite,
              factor.isFinite, factor > 0 else { return }
        let before = crop(in: view, remote: remote) ?? CGRect(origin: .zero, size: remote)
        let fit = min(view.width / remote.width, view.height / remote.height)
        let pixel = CGPoint(x: before.midX + (start.x - view.width / 2) / (fit * scale),
                            y: before.midY + (start.y - view.height / 2) / (fit * scale))
        scale = min(Self.maximumScale, max(1, scale * factor))
        center.x = (pixel.x - (end.x - view.width / 2) / (fit * scale)) / remote.width
        center.y = (pixel.y - (end.y - view.height / 2) / (fit * scale)) / remote.height
        // Discard overscroll so a reversal starts moving the picture immediately.
        let after = crop(in: view, remote: remote) ?? CGRect(origin: .zero, size: remote)
        center = CGPoint(x: after.midX / remote.width, y: after.midY / remote.height)
    }
}
