import CoreGraphics
import Foundation

/// Turns two-finger travel into wheel clicks, as `WheelScroller` sends them.
/// VNC and RDP only have wheel clicks, so many clicks go out per point of finger
/// travel, more per point the faster the fingers go. Pure, so it can be tested
/// without UIKit or a display link.
struct WheelAccumulator: Equatable, Sendable {
    /// Finger travel (points) per wheel click, at slow speeds.
    static let step: CGFloat = 3
    /// The most clicks one movement sends; past this the rest is dropped.
    static let maximumClicks = 60

    private(set) var pending = CGPoint.zero

    /// Adds a finger movement `d` (points) at `speed` (points a second) and returns
    /// the wheel button bits to send, vertical clicks first.
    mutating func feed(_ d: CGPoint, speed: CGFloat) -> [UInt8] {
        let gain = 1 + min(speed / 800, 3)
        pending.x += d.x * gain; pending.y += d.y * gain
        // Mostly one direction at a time, as a trackpad's scrolling locks to an axis.
        if abs(pending.y) > abs(pending.x) * 2 { pending.x = 0 } else if abs(pending.x) > abs(pending.y) * 2 { pending.y = 0 }
        var bits: [UInt8] = []
        while abs(pending.y) >= Self.step, bits.count < Self.maximumClicks {
            bits.append(pending.y > 0 ? Buttons.wheelUp : Buttons.wheelDown)
            pending.y -= pending.y > 0 ? Self.step : -Self.step
        }
        while abs(pending.x) >= Self.step, bits.count < Self.maximumClicks {
            bits.append(pending.x > 0 ? Buttons.wheelLeft : Buttons.wheelRight)
            pending.x -= pending.x > 0 ? Self.step : -Self.step
        }
        if bits.count == Self.maximumClicks { pending = .zero }
        return bits
    }
}

/// The iPhone's virtual trackpad: where the pointer goes (remote pixels) for a
/// finger movement, given the part of the remote picture a view shows.
enum TrackpadPointer {
    /// Where the pointer starts: the middle of what the view shows.
    static func start(in crop: CGRect) -> CGPoint {
        CGPoint(x: crop.midX, y: crop.midY)
    }

    /// Moves `cursor` by a finger movement `d` (view points), faster for fast swipes,
    /// and keeps it inside `crop` as shown in a view of `size`.
    static func moved(_ cursor: CGPoint, by d: CGPoint, speed: CGFloat, in size: CGSize, crop: CGRect) -> CGPoint {
        let gain = DesktopViewport.pixelsPerPoint(in: size, crop: crop) * (1 + min(speed / 800, 2))
        let p = CGPoint(x: cursor.x + d.x * gain, y: cursor.y + d.y * gain)
        return DesktopViewport.clamp(p, to: crop)
    }
}
