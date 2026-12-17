import XCTest
@testable import RemoteZen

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
        for factor in [CGFloat.nan, .infinity, -1, 0] {
            viewport.adjust(by: factor, from: middle, to: middle, in: phone, remote: remote)
        }
        viewport.adjust(by: 2, from: middle, to: middle, in: .zero, remote: remote)
        viewport.adjust(by: 2, from: middle, to: middle, in: phone, remote: .zero)
        XCTAssertEqual(viewport.scale, 1)
        XCTAssertNil(viewport.crop(in: phone, remote: remote))
    }

    func testEffectiveCropPrecedenceAndClamping() {
        let dual = CGSize(width: 3840, height: 1080)
        let leftDisplay = CGRect(x: 0, y: 0, width: 1920, height: 1080)
        let rightDisplay = CGRect(x: 1920, y: 0, width: 1920, height: 1080)

        XCTAssertEqual(
            DesktopViewport.effectiveCrop(remoteSize: dual),
            CGRect(origin: .zero, size: dual)
        )
        XCTAssertEqual(
            DesktopViewport.effectiveCrop(remoteSize: dual, primaryCrop: leftDisplay),
            leftDisplay
        )
        // Separate Windows ownCrop overrides primaryCrop.
        XCTAssertEqual(
            DesktopViewport.effectiveCrop(remoteSize: dual, overrideCrop: rightDisplay, primaryCrop: leftDisplay),
            rightDisplay
        )
        // Partially out-of-bounds crop is clipped to remoteSize.
        let oversized = CGRect(x: 3000, y: -100, width: 1200, height: 1500)
        XCTAssertEqual(
            DesktopViewport.effectiveCrop(remoteSize: dual, overrideCrop: oversized),
            CGRect(x: 3000, y: 0, width: 840, height: 1080)
        )
    }

    func testEffectiveCropFallbackForInvalidAndZeroInputs() {
        let dual = CGSize(width: 3840, height: 1080)
        let full = CGRect(origin: .zero, size: dual)
        let primary = CGRect(x: 0, y: 0, width: 1920, height: 1080)

        let invalidCrops: [CGRect] = [
            CGRect(x: 4000, y: 0, width: 500, height: 500),
            CGRect(x: 100, y: 100, width: 0, height: 500),
            CGRect(x: 100, y: 100, width: 500, height: 0),
            CGRect(x: 100, y: 100, width: -200, height: 500),
            .null,
            CGRect(x: CGFloat.nan, y: 0, width: 500, height: 500),
            CGRect(x: 0, y: 0, width: CGFloat.infinity, height: 500),
        ]
        for invalid in invalidCrops {
            // An invalid overrideCrop falls back to the full remote picture, not primaryCrop.
            XCTAssertEqual(
                DesktopViewport.effectiveCrop(remoteSize: dual, overrideCrop: invalid, primaryCrop: primary),
                full
            )
        }

        XCTAssertEqual(DesktopViewport.effectiveCrop(remoteSize: .zero, primaryCrop: primary), .zero)
        XCTAssertEqual(DesktopViewport.effectiveCrop(remoteSize: CGSize(width: -10, height: 100)), .zero)
    }

    func testFitRectLetterboxPillarboxAndZeroSizes() {
        // Letterbox: wide remote inside portrait phone.
        let letterbox = DesktopViewport.fitRect(in: phone, crop: CGRect(origin: .zero, size: remote))
        XCTAssertEqual(letterbox.origin.x, 0, accuracy: 0.001)
        XCTAssertEqual(letterbox.origin.y, 279, accuracy: 0.001)
        XCTAssertEqual(letterbox.width, 360, accuracy: 0.001)
        XCTAssertEqual(letterbox.height, 162, accuracy: 0.001)

        // Pillarbox: square crop inside wide view.
        let pillarbox = DesktopViewport.fitRect(
            in: CGSize(width: 1600, height: 800),
            crop: CGRect(x: 0, y: 0, width: 800, height: 800)
        )
        XCTAssertEqual(pillarbox, CGRect(x: 400, y: 0, width: 800, height: 800))

        // Zero and invalid sizes.
        XCTAssertEqual(DesktopViewport.fitRect(in: .zero, crop: CGRect(origin: .zero, size: remote)), .zero)
        XCTAssertEqual(DesktopViewport.fitRect(in: phone, crop: .zero), .zero)
        XCTAssertEqual(DesktopViewport.fitRect(in: phone, crop: CGRect(x: 0, y: 0, width: -10, height: 10)), .zero)
        XCTAssertEqual(DesktopViewport.fitRect(in: CGSize(width: CGFloat.nan, height: 100), crop: CGRect(origin: .zero, size: remote)), .zero)
    }

    func testBidirectionalPointMappingAcrossLetterboxPillarboxAndMultiDisplay() throws {
        // Letterbox round-trip.
        let fullRemote = CGRect(origin: .zero, size: remote)
        let centerView = DesktopViewport.viewPoint(CGPoint(x: 1200, y: 540), in: phone, crop: fullRemote)
        XCTAssertEqual(centerView.x, 180, accuracy: 0.001)
        XCTAssertEqual(centerView.y, 360, accuracy: 0.001)
        let centerRemote = DesktopViewport.remotePoint(centerView, in: phone, crop: fullRemote)
        XCTAssertEqual(centerRemote.0, 1200)
        XCTAssertEqual(centerRemote.1, 540)

        // Pillarbox round-trip.
        let wideView = CGSize(width: 1600, height: 800)
        let squareCrop = CGRect(x: 0, y: 0, width: 800, height: 800)
        let pillarPoint = DesktopViewport.viewPoint(CGPoint(x: 200.5, y: 600.5), in: wideView, crop: squareCrop)
        XCTAssertEqual(pillarPoint.x, 600.5, accuracy: 0.001)
        XCTAssertEqual(pillarPoint.y, 600.5, accuracy: 0.001)
        let pillarRemote = DesktopViewport.remotePoint(pillarPoint, in: wideView, crop: squareCrop)
        XCTAssertEqual(pillarRemote.0, 200)
        XCTAssertEqual(pillarRemote.1, 600)

        // Multi-display crop (right monitor in 3840x1080).
        let rightDisplay = CGRect(x: 1920, y: 0, width: 1920, height: 1080)
        let winSize = CGSize(width: 960, height: 540)
        let rightMid = DesktopViewport.viewPoint(CGPoint(x: 2880, y: 540), in: winSize, crop: rightDisplay)
        XCTAssertEqual(rightMid.x, 480, accuracy: 0.001)
        XCTAssertEqual(rightMid.y, 270, accuracy: 0.001)
        let rightBack = DesktopViewport.remotePoint(rightMid, in: winSize, crop: rightDisplay)
        XCTAssertEqual(rightBack.0, 2880)
        XCTAssertEqual(rightBack.1, 540)

        // Zoomed crop round-trip.
        viewport.adjust(by: 2, from: CGPoint(x: 270, y: 360), to: middle, in: phone, remote: remote)
        let zoomedCrop = try XCTUnwrap(viewport.crop(in: phone, remote: remote))
        let samplePixel = CGPoint(x: zoomedCrop.minX + 300.5, y: zoomedCrop.minY + 400.5)
        let mappedView = DesktopViewport.viewPoint(samplePixel, in: phone, crop: zoomedCrop)
        let mappedRemote = DesktopViewport.remotePoint(mappedView, in: phone, crop: zoomedCrop)
        XCTAssertEqual(mappedRemote.0, UInt16(samplePixel.x.rounded(.down)))
        XCTAssertEqual(mappedRemote.1, UInt16(samplePixel.y.rounded(.down)))
    }

    func testRemotePointAndClampAtAllEdgesAndInvalidInputs() {
        let rightDisplay = CGRect(x: 1920, y: 0, width: 1920, height: 1080)
        let viewSize = CGSize(width: 960, height: 1080) // letterboxed

        // Outside all four edges of the view / letterbox bars.
        let topLeft = DesktopViewport.remotePoint(CGPoint(x: -500, y: -500), in: viewSize, crop: rightDisplay)
        XCTAssertEqual(topLeft.0, 1920)
        XCTAssertEqual(topLeft.1, 0)

        let bottomRight = DesktopViewport.remotePoint(CGPoint(x: 5000, y: 5000), in: viewSize, crop: rightDisplay)
        XCTAssertEqual(bottomRight.0, 3839)
        XCTAssertEqual(bottomRight.1, 1079)

        let leftBar = DesktopViewport.remotePoint(CGPoint(x: -1, y: 540), in: viewSize, crop: rightDisplay)
        XCTAssertEqual(leftBar.0, 1920)
        let topBar = DesktopViewport.remotePoint(CGPoint(x: 480, y: 0), in: viewSize, crop: rightDisplay)
        XCTAssertEqual(topBar.1, 0)
        let bottomBar = DesktopViewport.remotePoint(CGPoint(x: 480, y: 1080), in: viewSize, crop: rightDisplay)
        XCTAssertEqual(bottomBar.1, 1079)

        // Direct clamp checks at all four edges.
        XCTAssertEqual(DesktopViewport.clamp(CGPoint(x: 0, y: -50), to: rightDisplay), CGPoint(x: 1920, y: 0))
        XCTAssertEqual(DesktopViewport.clamp(CGPoint(x: 9999, y: 9999), to: rightDisplay), CGPoint(x: 3839, y: 1079))
        XCTAssertEqual(DesktopViewport.clamp(CGPoint(x: 2500, y: 500), to: rightDisplay), CGPoint(x: 2500, y: 500))
        // Empty crop returns input unchanged.
        XCTAssertEqual(DesktopViewport.clamp(CGPoint(x: 42, y: 24), to: .zero), CGPoint(x: 42, y: 24))

        // Zero sizes and non-finite coordinates are safe.
        let zeroSizeRemote = DesktopViewport.remotePoint(middle, in: .zero, crop: rightDisplay)
        XCTAssertEqual(zeroSizeRemote.0, 0)
        XCTAssertEqual(zeroSizeRemote.1, 0)
        let nanRemote = DesktopViewport.remotePoint(CGPoint(x: CGFloat.nan, y: 10), in: viewSize, crop: rightDisplay)
        XCTAssertEqual(nanRemote.0, 0)
        XCTAssertEqual(nanRemote.1, 0)
        XCTAssertEqual(DesktopViewport.viewPoint(CGPoint(x: 100, y: 100), in: .zero, crop: rightDisplay), .zero)
        XCTAssertEqual(DesktopViewport.viewPoint(CGPoint(x: CGFloat.nan, y: 100), in: viewSize, crop: rightDisplay), .zero)
    }

    func testPixelsPerPointAcrossZoomAndZeroSizes() throws {
        let full = CGRect(origin: .zero, size: remote)
        XCTAssertEqual(DesktopViewport.pixelsPerPoint(in: phone, crop: full), 2400.0 / 360.0, accuracy: 0.001)

        viewport.adjust(by: 2, from: middle, to: middle, in: phone, remote: remote)
        let zoomed = try XCTUnwrap(viewport.crop(in: phone, remote: remote))
        XCTAssertEqual(DesktopViewport.pixelsPerPoint(in: phone, crop: zoomed), 1200.0 / 360.0, accuracy: 0.001)

        let pillarCrop = CGRect(x: 0, y: 0, width: 1080, height: 1080)
        XCTAssertEqual(
            DesktopViewport.pixelsPerPoint(in: CGSize(width: 1600, height: 540), crop: pillarCrop),
            2.0,
            accuracy: 0.001
        )

        XCTAssertEqual(DesktopViewport.pixelsPerPoint(in: .zero, crop: full), 1)
        XCTAssertEqual(DesktopViewport.pixelsPerPoint(in: phone, crop: .zero), 1)
    }

    func testProjectionUVAndNDCRects() throws {
        // Exact aspect match.
        let full = try XCTUnwrap(
            DesktopViewport.projection(
                crop: CGRect(x: 0, y: 0, width: 1920, height: 1080),
                textureSize: CGSize(width: 1920, height: 1080),
                drawableSize: CGSize(width: 1920, height: 1080)
            )
        )
        XCTAssertEqual(full.uvRect, SIMD4<Float>(0, 0, 1, 1))
        XCTAssertEqual(full.ndcRect, SIMD4<Float>(-1, -1, 2, 2))

        // Letterbox.
        let letterbox = try XCTUnwrap(
            DesktopViewport.projection(
                crop: CGRect(x: 0, y: 0, width: 2000, height: 1000),
                textureSize: CGSize(width: 2000, height: 1000),
                drawableSize: CGSize(width: 1000, height: 1000)
            )
        )
        XCTAssertEqual(letterbox.uvRect, SIMD4<Float>(0, 0, 1, 1))
        XCTAssertEqual(letterbox.ndcRect, SIMD4<Float>(-1, -0.5, 2, 1))

        // Pillarbox + multi-display right-half crop.
        let rightHalf = try XCTUnwrap(
            DesktopViewport.projection(
                crop: CGRect(x: 1920, y: 0, width: 1920, height: 1080),
                textureSize: CGSize(width: 3840, height: 1080),
                drawableSize: CGSize(width: 3840, height: 1080)
            )
        )
        XCTAssertEqual(rightHalf.uvRect, SIMD4<Float>(0.5, 0, 0.5, 1))
        XCTAssertEqual(rightHalf.ndcRect, SIMD4<Float>(-0.5, -1, 1, 2))

        // Zoomed sub-crop.
        let zoomed = try XCTUnwrap(
            DesktopViewport.projection(
                crop: CGRect(x: 600, y: 270, width: 1200, height: 540),
                textureSize: CGSize(width: 2400, height: 1080),
                drawableSize: CGSize(width: 1200, height: 540)
            )
        )
        XCTAssertEqual(zoomed.uvRect, SIMD4<Float>(0.25, 0.25, 0.5, 0.5))
        XCTAssertEqual(zoomed.ndcRect, SIMD4<Float>(-1, -1, 2, 2))

        // Zero / invalid inputs return nil.
        XCTAssertNil(DesktopViewport.projection(crop: .zero, textureSize: remote, drawableSize: phone))
        XCTAssertNil(DesktopViewport.projection(crop: CGRect(origin: .zero, size: remote), textureSize: .zero, drawableSize: phone))
        XCTAssertNil(DesktopViewport.projection(crop: CGRect(origin: .zero, size: remote), textureSize: remote, drawableSize: .zero))
    }
}
