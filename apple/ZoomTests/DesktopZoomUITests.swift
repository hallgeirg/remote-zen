import XCTest

final class DesktopZoomUITests: XCTestCase {
    @MainActor
    private func openDesktop(sideKeys: Bool = true, fullScreen: Bool = false) -> XCUIApplication {
        continueAfterFailure = false
        let app = XCUIApplication()
        app.launchEnvironment["RZ_AUTOTEST"] = "testscreen"
        app.launchEnvironment["RZ_AUTOTEST_KIND"] = "desktop"
        app.launchArguments = ["-showSideKeys", sideKeys ? "YES" : "NO",
                               "-desktopFullScreen", fullScreen ? "YES" : "NO"]
        app.launch()
        XCTAssertTrue(app.wait(for: .runningForeground, timeout: 20))
        let zoom = app.buttons["Zoom Desktop"]
        let ready = expectation(for: NSPredicate { item, _ in
            guard let button = item as? XCUIElement else { return false }
            return button.exists && button.isHittable && button.isEnabled
        }, evaluatedWith: zoom)
        wait(for: [ready], timeout: 20)
        return app
    }

    @MainActor
    func testPhonePinchesDirectlyAndTwoFingerTapStaysInControlMode() throws {
        try XCTSkipUnless(UIDevice.current.userInterfaceIdiom == .phone)
        let app = openDesktop()
        let area = app.otherElements["Zoom Area"]
        // UIKeyInput makes iOS expose the Metal surface as a TextView.
        // Identify the unique picture independent of its accessibility role.
        let picture = app.descendants(matching: .any).matching(identifier: "Desktop picture").element
        XCTAssertTrue(picture.waitForExistence(timeout: 5))
        picture.twoFingerTap()
        XCTAssertFalse(area.exists)
        picture.pinch(withScale: 2.2, velocity: 3)
        XCTAssertTrue(area.waitForExistence(timeout: 5))
        XCTAssertTrue(app.buttons["Zoom Out"].isEnabled)
        capture("Direct pinch on the desktop")
        app.buttons["Done"].tap()
        XCTAssertFalse(area.exists)
        XCTAssertTrue(picture.isHittable)
    }

    @MainActor
    func testPinchPanResumeAndFit() throws {
        let app = openDesktop()
        let zoom = app.buttons["Zoom Desktop"]
        zoom.tap()
        let area = app.otherElements["Zoom Area"]
        XCTAssertTrue(area.waitForExistence(timeout: 5))
        let out = app.buttons["Zoom Out"]
        XCTAssertFalse(out.isEnabled)
        capture("Zoom controls")
        area.pinch(withScale: 2.5, velocity: 3)
        XCTAssertTrue(out.isEnabled)
        area.swipeLeft()
        capture("Panned")
        let level = try XCTUnwrap(app.staticTexts["Zoom"].value as? String)
        app.buttons["Done"].tap()
        XCTAssertFalse(area.exists)
        capture("Control while zoomed")
        // Only now should a tap move the test screen's white marker.
        app.coordinate(withNormalizedOffset: CGVector(dx: 0.7, dy: 0.6)).tap()
        zoom.tap()
        XCTAssertEqual(app.staticTexts["Zoom"].value as? String, level)
        area.pinch(withScale: 0.6, velocity: -2)
        XCTAssertNotEqual(app.staticTexts["Zoom"].value as? String, level)
        app.buttons["Zoom In"].tap()
        app.buttons["Fit Desktop"].tap()
        XCTAssertFalse(area.exists)
        capture("Back to fit")
        zoom.tap()
        XCTAssertFalse(out.isEnabled)
    }

    @MainActor
    func testZoomInFullScreenAndLandscape() throws {
        let app = openDesktop(fullScreen: true)
        app.buttons["Zoom Desktop"].tap()
        let plus = app.buttons["Zoom In"]
        XCTAssertTrue(plus.isHittable)
        plus.tap()
        let level = try XCTUnwrap(app.staticTexts["Zoom"].value as? String)
        capture("Full screen")
        let area = app.otherElements["Zoom Area"]
        XCUIDevice.shared.orientation = .landscapeLeft
        defer { XCUIDevice.shared.orientation = .portrait }
        let rotated = expectation(for: NSPredicate { object, _ in
            guard let frame = (object as? XCUIElement)?.frame else { return false }
            return frame.width > frame.height
        }, evaluatedWith: area)
        wait(for: [rotated], timeout: 8)
        XCTAssertTrue(plus.isHittable)
        XCTAssertEqual(app.staticTexts["Zoom"].value as? String, level)
        area.swipeUp()
        capture("Landscape")
        app.buttons["Done"].tap()
        XCTAssertTrue(app.buttons["Zoom Desktop"].isHittable)
    }

    @MainActor
    func testZoomFromToolbarWhenSideKeysAreHidden() {
        let app = openDesktop(sideKeys: false)
        app.buttons["Zoom Desktop"].tap()
        app.buttons["Zoom In"].tap()
        XCTAssertTrue(app.buttons["Zoom Out"].isEnabled)
        capture("No side bar")
        app.buttons["Fit Desktop"].tap()
        XCTAssertFalse(app.otherElements["Zoom Area"].exists)
    }

    @MainActor
    private func capture(_ name: String) {
        // The application screenshot can clip a landscape window to portrait bounds.
        let attachment = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
        attachment.name = name
        attachment.lifetime = .keepAlways
        add(attachment)
    }
}
