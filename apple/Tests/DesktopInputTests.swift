import XCTest
@testable import RemoteZen

final class WheelAccumulatorTests: XCTestCase {
    private var wheel = WheelAccumulator()

    func testSlowTravelSendsOneClickPerStepAndCarriesTheRest() {
        XCTAssertEqual(wheel.feed(CGPoint(x: 0, y: 9), speed: 0), Array(repeating: Buttons.wheelUp, count: 3))
        XCTAssertEqual(wheel.pending, .zero)

        XCTAssertEqual(wheel.feed(CGPoint(x: 0, y: 4), speed: 0), [Buttons.wheelUp])
        XCTAssertEqual(wheel.pending.y, 1, accuracy: 0.0001)
        XCTAssertEqual(wheel.feed(CGPoint(x: 0, y: 2), speed: 0), [Buttons.wheelUp])
        XCTAssertEqual(wheel.pending.y, 0, accuracy: 0.0001)

        XCTAssertEqual(wheel.feed(CGPoint(x: 0, y: -7), speed: 0), [Buttons.wheelDown, Buttons.wheelDown])
        XCTAssertEqual(wheel.pending.y, -1, accuracy: 0.0001)
        XCTAssertEqual(wheel.feed(CGPoint(x: 0, y: 1), speed: 0), [])
    }

    func testScrollingLocksToTheMainAxisUnlessDiagonal() {
        // Mostly vertical: the sideways drift is dropped.
        XCTAssertEqual(wheel.feed(CGPoint(x: 1, y: 6), speed: 0), [Buttons.wheelUp, Buttons.wheelUp])
        XCTAssertEqual(wheel.pending, .zero)

        // Mostly horizontal: the vertical drift is dropped.
        XCTAssertEqual(wheel.feed(CGPoint(x: -6, y: 1), speed: 0), [Buttons.wheelRight, Buttons.wheelRight])
        XCTAssertEqual(wheel.pending, .zero)

        // Diagonal: both axes, vertical clicks first.
        XCTAssertEqual(
            wheel.feed(CGPoint(x: 6, y: 6), speed: 0),
            [Buttons.wheelUp, Buttons.wheelUp, Buttons.wheelLeft, Buttons.wheelLeft]
        )
    }

    func testFasterFingersSendMoreClicksUpToACap() {
        XCTAssertEqual(wheel.feed(CGPoint(x: 0, y: 3), speed: 800).count, 2)
        XCTAssertEqual(wheel.pending, .zero)
        XCTAssertEqual(wheel.feed(CGPoint(x: 0, y: 3), speed: 100_000).count, 4)
        XCTAssertEqual(wheel.pending, .zero)
    }

    func testALongFlickIsCappedAndForgetsTheRest() {
        let bits = wheel.feed(CGPoint(x: 0, y: -300), speed: 0)
        XCTAssertEqual(bits, Array(repeating: Buttons.wheelDown, count: WheelAccumulator.maximumClicks))
        XCTAssertEqual(wheel.pending, .zero)
    }
}

final class TrackpadPointerTests: XCTestCase {
    // A very wide monitor on a portrait phone: 2400 / 360 remote pixels per point.
    private let remote = CGRect(x: 0, y: 0, width: 2400, height: 1080)
    private let phone = CGSize(width: 360, height: 720)

    func testStartsInTheMiddleOfWhatIsShown() {
        XCTAssertEqual(TrackpadPointer.start(in: remote), CGPoint(x: 1200, y: 540))
        let zoomed = CGRect(x: 1200, y: 0, width: 1200, height: 1080)
        XCTAssertEqual(TrackpadPointer.start(in: zoomed), CGPoint(x: 1800, y: 540))
    }

    func testMovesByRemotePixelsPerPointAndFasterForFastSwipes() {
        let start = CGPoint(x: 1200, y: 540)
        let slow = TrackpadPointer.moved(start, by: CGPoint(x: 9, y: -3), speed: 0, in: phone, crop: remote)
        XCTAssertEqual(slow.x, 1260, accuracy: 0.001)
        XCTAssertEqual(slow.y, 520, accuracy: 0.001)

        let fast = TrackpadPointer.moved(start, by: CGPoint(x: 9, y: 0), speed: 800, in: phone, crop: remote)
        XCTAssertEqual(fast.x, 1320, accuracy: 0.001)

        let capped = TrackpadPointer.moved(start, by: CGPoint(x: 9, y: 0), speed: 100_000, in: phone, crop: remote)
        XCTAssertEqual(capped.x, 1380, accuracy: 0.001)
    }

    func testZoomingInSlowsThePointerAndKeepsItInsideTheZoomedCrop() {
        // 2x zoom on the right half: 1200 / 360 remote pixels per point.
        let zoomed = CGRect(x: 1200, y: 0, width: 1200, height: 1080)
        let moved = TrackpadPointer.moved(CGPoint(x: 1800, y: 540), by: CGPoint(x: 30, y: 0), speed: 0, in: phone, crop: zoomed)
        XCTAssertEqual(moved.x, 1900, accuracy: 0.001)

        let left = TrackpadPointer.moved(CGPoint(x: 1500, y: 500), by: CGPoint(x: -200, y: 0), speed: 0, in: phone, crop: zoomed)
        XCTAssertEqual(left, CGPoint(x: 1200, y: 500))
    }

    func testClampsToTheLastPixelOfThePicture() {
        let far = TrackpadPointer.moved(CGPoint(x: 1200, y: 540), by: CGPoint(x: 1000, y: -1000), speed: 0, in: phone, crop: remote)
        XCTAssertEqual(far, CGPoint(x: 2399, y: 0))
        let other = TrackpadPointer.moved(CGPoint(x: 1200, y: 540), by: CGPoint(x: -1000, y: 1000), speed: 0, in: phone, crop: remote)
        XCTAssertEqual(other, CGPoint(x: 0, y: 1079))
    }

    func testSeparateWindowsCropKeepsThePointerOnItsOwnDisplay() {
        let rightDisplay = CGRect(x: 1920, y: 0, width: 1920, height: 1080)
        let window = CGSize(width: 960, height: 540)
        let edge = TrackpadPointer.moved(CGPoint(x: 1920, y: 0), by: CGPoint(x: -5, y: -5), speed: 0, in: window, crop: rightDisplay)
        XCTAssertEqual(edge, CGPoint(x: 1920, y: 0))
        let inside = TrackpadPointer.moved(CGPoint(x: 1920, y: 0), by: CGPoint(x: 5, y: 5), speed: 0, in: window, crop: rightDisplay)
        XCTAssertEqual(inside, CGPoint(x: 1930, y: 10))
    }

    func testAnEmptyViewMovesOnePixelPerPointWithoutNaN() {
        let moved = TrackpadPointer.moved(CGPoint(x: 10, y: 10), by: CGPoint(x: 5, y: 5), speed: 0, in: .zero, crop: remote)
        XCTAssertEqual(moved, CGPoint(x: 15, y: 15))
        XCTAssertFalse(moved.x.isNaN || moved.y.isNaN)
    }
}
