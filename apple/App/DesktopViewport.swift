import CoreGraphics
import Foundation

/// Platform-agnostic seam for views that display a specific sub-rect of the
/// remote desktop (such as Separate Windows on macOS).
protocol DesktopCropProviding: AnyObject {
    var ownCrop: CGRect? { get }
}

/// Normalized texture UV and Metal NDC rectangles for drawing a cropped remote frame.
struct DesktopProjection: Equatable, Sendable {
    /// Normalized texture rectangle: `(u0, v0, width, height)` in `[0, 1]`, origin top-left.
    let uvRect: SIMD4<Float>
    /// Metal NDC rectangle: `(x0, y0_bottom, width, height)` in `[-1, 1]`, origin bottom-left.
    let ndcRect: SIMD4<Float>
}

/// A local crop of the original desktop texture. Store the centre as a fraction
/// so the same part of the picture stays in view on rotation or a remote resize.
struct DesktopViewport: Sendable {
    static let maximumScale: CGFloat = 8
    private(set) var scale: CGFloat = 1
    private var center = CGPoint(x: 0.5, y: 0.5)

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

    // MARK: Pure viewport and projection geometry

    private static func isValidSize(_ size: CGSize) -> Bool {
        size.width.isFinite && size.height.isFinite && size.width > 0 && size.height > 0
    }

    private static func isValidRect(_ rect: CGRect) -> Bool {
        !rect.isNull && rect.origin.x.isFinite && rect.origin.y.isFinite && isValidSize(rect.size)
    }

    /// Resolves the active remote pixel rect: `overrideCrop` (Separate Windows `ownCrop`)
    /// takes precedence over `primaryCrop`, clipped to `remoteSize`, with fallback to the
    /// full remote picture when the candidate crop is empty or outside bounds.
    static func effectiveCrop(
        remoteSize: CGSize,
        overrideCrop: CGRect? = nil,
        primaryCrop: CGRect? = nil
    ) -> CGRect {
        guard isValidSize(remoteSize) else { return .zero }
        let full = CGRect(origin: .zero, size: remoteSize)
        guard let candidate = overrideCrop ?? primaryCrop else { return full }
        guard isValidRect(candidate) else { return full }
        let clipped = candidate.intersection(full)
        return clipped.isNull || clipped.isEmpty ? full : clipped
    }

    /// Aspect-fit rectangle for `crop` inside a view or drawable of `size`.
    static func fitRect(in size: CGSize, crop: CGRect) -> CGRect {
        guard isValidSize(size), isValidRect(crop) else { return .zero }
        let s = min(size.width / crop.width, size.height / crop.height)
        let w = crop.width * s
        let h = crop.height * s
        return CGRect(x: (size.width - w) / 2, y: (size.height - h) / 2, width: w, height: h)
    }

    /// View point (origin top-left) → clamped remote pixel.
    static func remotePoint(_ point: CGPoint, in size: CGSize, crop: CGRect) -> (UInt16, UInt16) {
        let fit = fitRect(in: size, crop: crop)
        guard fit.width > 0, fit.height > 0, point.x.isFinite, point.y.isFinite else { return (0, 0) }
        let x = (crop.minX + (point.x - fit.minX) / fit.width * crop.width).rounded(.down)
        let y = (crop.minY + (point.y - fit.minY) / fit.height * crop.height).rounded(.down)
        let clamped = clamp(CGPoint(x: x, y: y), to: crop)
        let maxPixel = CGFloat(UInt16.max)
        return (
            UInt16(max(0, min(maxPixel, clamped.x))),
            UInt16(max(0, min(maxPixel, clamped.y)))
        )
    }

    /// Remote pixel → view point (origin top-left).
    static func viewPoint(_ point: CGPoint, in size: CGSize, crop: CGRect) -> CGPoint {
        let fit = fitRect(in: size, crop: crop)
        guard fit.width > 0, fit.height > 0, point.x.isFinite, point.y.isFinite else { return .zero }
        return CGPoint(
            x: fit.minX + (point.x - crop.minX) / crop.width * fit.width,
            y: fit.minY + (point.y - crop.minY) / crop.height * fit.height
        )
    }

    /// Remote pixels per view point as the crop is currently aspect-fit in `size`.
    static func pixelsPerPoint(in size: CGSize, crop: CGRect) -> CGFloat {
        let fit = fitRect(in: size, crop: crop)
        return fit.width > 0 ? crop.width / fit.width : 1
    }

    /// Clamps a remote pixel coordinate to `[crop.minX, crop.maxX - 1] × [crop.minY, crop.maxY - 1]`.
    static func clamp(_ point: CGPoint, to crop: CGRect) -> CGPoint {
        guard isValidRect(crop), point.x.isFinite, point.y.isFinite else { return point }
        return CGPoint(
            x: max(crop.minX, min(point.x, crop.maxX - 1)),
            y: max(crop.minY, min(point.y, crop.maxY - 1))
        )
    }

    /// Normalized texture UV and Metal NDC rectangles for rendering `crop` of a texture
    /// with `textureSize` into a drawable of `drawableSize`.
    static func projection(
        crop: CGRect,
        textureSize: CGSize,
        drawableSize: CGSize
    ) -> DesktopProjection? {
        guard isValidSize(textureSize), isValidSize(drawableSize) else { return nil }
        let fit = fitRect(in: drawableSize, crop: crop)
        guard fit.width > 0, fit.height > 0 else { return nil }
        let uv = SIMD4<Float>(
            Float(crop.minX / textureSize.width),
            Float(crop.minY / textureSize.height),
            Float(crop.width / textureSize.width),
            Float(crop.height / textureSize.height)
        )
        // NDC rect: x0, y0 (bottom), width, height.
        let ndc = SIMD4<Float>(
            Float(fit.minX / drawableSize.width * 2 - 1),
            Float(1 - fit.maxY / drawableSize.height * 2),
            Float(fit.width / drawableSize.width * 2),
            Float(fit.height / drawableSize.height * 2)
        )
        return DesktopProjection(uvRect: uv, ndcRect: ndc)
    }
}
