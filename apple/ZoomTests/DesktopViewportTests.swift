import XCTest

final class DesktopViewportTests: XCTestCase {
    // A very wide monitor seen in portrait, with space above and below.
    private let remote = CGSize(width: 2400, height: 1080)
    private let phone = CGSize(width: 360, height: 720)
    private let middle = CGPoint(x: 180, y: 360)
    private var viewport = DesktopViewport()

    func testPinchKeepsThePixelUnderMovingFingers() throws {
        let anchor = CGPoint(x: 270, y: 360)
        viewport.adjust(by: 2, from: anchor, to: middle, in: phone, remote: remote)
        let crop = try XCTUnwrap(viewport.crop(in: phone, remote: remote))
        XCTAssertEqual(crop, CGRect(x: 1200, y: 0, width: 1200, height: 1080))
        viewport.adjust(by: 3, from: middle, to: CGPoint(x: 120, y: 450), in: phone, remote: remote)
        let next = try XCTUnwrap(viewport.crop(in: phone, remote: remote))
        XCTAssertEqual(next.midX - 60 * next.width / phone.width, crop.midX, accuracy: 0.001)
        XCTAssertEqual(next.midY + 90 * next.height / phone.height, crop.midY, accuracy: 0.001)
    }

    func testBoundsAndImmediateReversalAtAnEdge() throws {
        viewport.adjust(by: 99, from: middle, to: middle, in: phone, remote: remote)
        XCTAssertEqual(viewport.scale, DesktopViewport.maximumScale)
        viewport.adjust(by: 1, from: middle, to: CGPoint(x: 5000, y: -5000), in: phone, remote: remote)
        let edge = try XCTUnwrap(viewport.crop(in: phone, remote: remote))
        XCTAssertEqual(edge.minX, 0)
        XCTAssertEqual(edge.maxY, remote.height)
        viewport.adjust(by: 1, from: middle, to: CGPoint(x: 168, y: 372), in: phone, remote: remote)
        let inside = try XCTUnwrap(viewport.crop(in: phone, remote: remote))
        XCTAssertEqual(inside.minX, 10, accuracy: 0.001)
        XCTAssertEqual(inside.maxY, remote.height - 10, accuracy: 0.001)
        viewport.adjust(by: 0.01, from: middle, to: middle, in: phone, remote: remote)
        XCTAssertEqual(viewport.scale, 1)
        XCTAssertNil(viewport.crop(in: phone, remote: remote))
    }

    func testRotationAndResolutionChangePreserveRelativeCenter() throws {
        let landscape = CGSize(width: 720, height: 360)
        viewport.adjust(by: 6, from: CGPoint(x: 240, y: 360), to: middle, in: phone, remote: remote)
        let crop = try XCTUnwrap(viewport.crop(in: landscape, remote: CGSize(width: 1200, height: 540)))
        XCTAssertEqual(crop.midX, 800, accuracy: 0.001)
        XCTAssertEqual(crop.midY, 270, accuracy: 0.001)
        XCTAssertEqual(crop.width / crop.height, 2, accuracy: 0.001)
    }

    func testNoFrameAndInvalidGesturesAreHarmless() {
        viewport.adjust(by: 4, from: CGPoint(x: CGFloat.nan, y: 0), to: middle, in: phone, remote: remote)
        for factor in [CGFloat.nan, .infinity, -1, 0] {
            viewport.adjust(by: factor, from: middle, to: middle, in: phone, remote: remote)
        }
        viewport.adjust(by: 2, from: middle, to: middle, in: .zero, remote: remote)
        viewport.adjust(by: 2, from: middle, to: middle, in: phone, remote: .zero)
        XCTAssertEqual(viewport.scale, 1)
        XCTAssertNil(viewport.crop(in: phone, remote: remote))
    }

    func testZoomStaysInsideAnOffsetMacDisplay() {
        let display = CGRect(x: 1920, y: 360, width: 2400, height: 1080)
        viewport.adjust(by: 2, from: middle, to: middle, in: phone, remote: display.size)
        XCTAssertEqual(viewport.crop(in: phone, within: display), CGRect(x: 2520, y: 360, width: 1200, height: 1080))
        viewport.adjust(by: 8, from: middle, to: CGPoint(x: -5000, y: -5000), in: phone, remote: display.size)
        XCTAssertTrue(display.contains(viewport.crop(in: phone, within: display)))
    }
}
