import XCTest
@testable import RemoteZen

private final class StubCropView: DesktopCropProviding {
    var ownCrop: CGRect?
    init(ownCrop: CGRect? = nil) {
        self.ownCrop = ownCrop
    }
}

final class MetalSurfaceRendererTests: XCTestCase {
    private let dualTexture = CGSize(width: 3840, height: 1080)
    private let leftDisplay = CGRect(x: 0, y: 0, width: 1920, height: 1080)
    private let rightDisplay = CGRect(x: 1920, y: 0, width: 1920, height: 1080)

    func testProjectionPrefersOwnCropOverPrimaryCropAndFullScreen() throws {
        let secondaryView = StubCropView(ownCrop: rightDisplay)
        let primaryView = StubCropView(ownCrop: nil)
        let plainObject = NSObject()
        let drawable = CGSize(width: 1920, height: 1080)

        // Separate Windows view: ownCrop wins over primaryCrop.
        let secondary = try XCTUnwrap(
            MetalSurfaceRenderer.projection(
                for: secondaryView,
                primaryCrop: leftDisplay,
                textureSize: dualTexture,
                drawableSize: drawable
            )
        )
        XCTAssertEqual(secondary.uvRect, SIMD4<Float>(0.5, 0, 0.5, 1))
        XCTAssertEqual(secondary.ndcRect, SIMD4<Float>(-1, -1, 2, 2))

        // Primary view without ownCrop uses primaryCrop.
        let primary = try XCTUnwrap(
            MetalSurfaceRenderer.projection(
                for: primaryView,
                primaryCrop: leftDisplay,
                textureSize: dualTexture,
                drawableSize: drawable
            )
        )
        XCTAssertEqual(primary.uvRect, SIMD4<Float>(0, 0, 0.5, 1))
        XCTAssertEqual(primary.ndcRect, SIMD4<Float>(-1, -1, 2, 2))

        // Non-conforming view without primaryCrop renders the full dual-display texture letterboxed.
        let full = try XCTUnwrap(
            MetalSurfaceRenderer.projection(
                for: plainObject,
                primaryCrop: nil,
                textureSize: dualTexture,
                drawableSize: drawable
            )
        )
        XCTAssertEqual(full.uvRect, SIMD4<Float>(0, 0, 1, 1))
        XCTAssertEqual(full.ndcRect, SIMD4<Float>(-1, -0.5, 2, 1))
    }

    func testProjectionHandlesInvalidCropsAndZeroSizes() throws {
        let outOfBoundsView = StubCropView(ownCrop: CGRect(x: 5000, y: 0, width: 400, height: 400))
        let clippedView = StubCropView(ownCrop: CGRect(x: 2880, y: -200, width: 2000, height: 2000))
        let drawable = CGSize(width: 960, height: 1080)

        // Invalid ownCrop falls back to full texture rather than crashing or using primaryCrop.
        let fallback = try XCTUnwrap(
            MetalSurfaceRenderer.projection(
                for: outOfBoundsView,
                primaryCrop: leftDisplay,
                textureSize: dualTexture,
                drawableSize: CGSize(width: 3840, height: 1080)
            )
        )
        XCTAssertEqual(fallback.uvRect, SIMD4<Float>(0, 0, 1, 1))
        XCTAssertEqual(fallback.ndcRect, SIMD4<Float>(-1, -1, 2, 2))

        // Partially out-of-bounds ownCrop is clipped to texture bounds (x: 2880..3840, y: 0..1080).
        let clipped = try XCTUnwrap(
            MetalSurfaceRenderer.projection(
                for: clippedView,
                primaryCrop: leftDisplay,
                textureSize: dualTexture,
                drawableSize: drawable
            )
        )
        XCTAssertEqual(clipped.uvRect, SIMD4<Float>(0.75, 0, 0.25, 1))
        XCTAssertEqual(clipped.ndcRect, SIMD4<Float>(-1, -1, 2, 2))

        XCTAssertNil(
            MetalSurfaceRenderer.projection(
                for: nil,
                primaryCrop: leftDisplay,
                textureSize: .zero,
                drawableSize: drawable
            )
        )
        XCTAssertNil(
            MetalSurfaceRenderer.projection(
                for: nil,
                primaryCrop: leftDisplay,
                textureSize: dualTexture,
                drawableSize: .zero
            )
        )
    }

    func testRedrawCoalescerBatchesBurstsAndAllowsFollowUp() {
        var scheduled: [() -> Void] = []
        let coalescer = RedrawCoalescer { work in
            scheduled.append(work)
        }

        var flushCount = 0
        XCTAssertTrue(coalescer.request { flushCount += 1 })
        XCTAssertFalse(coalescer.request { flushCount += 1 })
        XCTAssertFalse(coalescer.request { flushCount += 1 })
        XCTAssertEqual(scheduled.count, 1)
        XCTAssertEqual(flushCount, 0)

        scheduled.removeFirst()()
        XCTAssertEqual(flushCount, 1)

        // A request issued after the flush schedules a new pass.
        XCTAssertTrue(coalescer.request { flushCount += 1 })
        XCTAssertEqual(scheduled.count, 1)
        scheduled.removeFirst()()
        XCTAssertEqual(flushCount, 2)

        // A re-entrant request during flush schedules a follow-up pass.
        var followUpCount = 0
        XCTAssertTrue(coalescer.request {
            flushCount += 1
            XCTAssertTrue(coalescer.request { followUpCount += 1 })
        })
        XCTAssertEqual(scheduled.count, 1)
        scheduled.removeFirst()()
        XCTAssertEqual(flushCount, 3)
        XCTAssertEqual(scheduled.count, 1)
        scheduled.removeFirst()()
        XCTAssertEqual(followUpCount, 1)
    }

    func testRendererStateAndControllerDelegationWithoutGPU() {
        var scheduled: [() -> Void] = []
        let coalescer = RedrawCoalescer { work in
            scheduled.append(work)
        }
        let renderer = MetalSurfaceRenderer(device: nil, redrawCoalescer: coalescer)
        let controller = DesktopController(renderer: renderer)

        XCTAssertEqual(controller.remoteSize, .zero)
        XCTAssertNil(controller.view)

        controller.resized(width: 3840, height: 1080)
        XCTAssertEqual(controller.remoteSize, dualTexture)
        XCTAssertEqual(scheduled.count, 1)

        // Burst of crop changes while a redraw is already queued stays coalesced.
        controller.primaryCrop = leftDisplay
        XCTAssertEqual(scheduled.count, 1)

        let secondaryView = StubCropView(ownCrop: rightDisplay)
        XCTAssertEqual(controller.crop(for: secondaryView), rightDisplay)
        XCTAssertEqual(controller.crop(for: nil), leftDisplay)

        // Draining the scheduled pass allows the next crop change to schedule again.
        scheduled.removeFirst()()
        controller.primaryCrop = nil
        XCTAssertEqual(scheduled.count, 1)
        XCTAssertEqual(controller.crop(for: nil), CGRect(origin: .zero, size: dualTexture))
    }

    func testCanUploadRegionValidatesBoundsStrideAndByteCount() {
        // Valid full-frame and sub-rect uploads.
        XCTAssertTrue(
            MetalSurfaceRenderer.canUploadRegion(
                x: 0, y: 0, width: 100, height: 50,
                textureWidth: 100, textureHeight: 50,
                byteCount: 100 * 50 * 4
            )
        )
        XCTAssertTrue(
            MetalSurfaceRenderer.canUploadRegion(
                x: 20, y: 10, width: 80, height: 40,
                textureWidth: 100, textureHeight: 50,
                bytesPerRow: 80 * 4 + 16
            )
        )

        // Zero dimensions or out-of-bounds rects are rejected.
        XCTAssertFalse(
            MetalSurfaceRenderer.canUploadRegion(
                x: 0, y: 0, width: 0, height: 10,
                textureWidth: 100, textureHeight: 50
            )
        )
        XCTAssertFalse(
            MetalSurfaceRenderer.canUploadRegion(
                x: 50, y: 0, width: 51, height: 10,
                textureWidth: 100, textureHeight: 50
            )
        )
        XCTAssertFalse(
            MetalSurfaceRenderer.canUploadRegion(
                x: 0, y: 40, width: 10, height: 11,
                textureWidth: 100, textureHeight: 50
            )
        )

        // Insufficient byte count or stride is rejected.
        XCTAssertFalse(
            MetalSurfaceRenderer.canUploadRegion(
                x: 0, y: 0, width: 10, height: 10,
                textureWidth: 100, textureHeight: 50,
                byteCount: 10 * 10 * 4 - 1
            )
        )
        XCTAssertFalse(
            MetalSurfaceRenderer.canUploadRegion(
                x: 0, y: 0, width: 10, height: 10,
                textureWidth: 100, textureHeight: 50,
                bytesPerRow: 10 * 4 - 4
            )
        )
    }
}
