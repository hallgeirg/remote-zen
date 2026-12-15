import XCTest

final class DesktopZoomUITests: XCTestCase {
    @MainActor
    func testPinchPanResumeAndFit() throws {
        continueAfterFailure = false
        let app = XCUIApplication()
        app.launchEnvironment["RZ_AUTOTEST"] = "testscreen"
        app.launchEnvironment["RZ_AUTOTEST_KIND"] = "desktop"
        app.launchArguments = ["-showSideKeys", "YES", "-desktopFullScreen", "NO"]
        app.launch()

        let zoom = app.buttons["Zoom Desktop"]
        XCTAssertTrue(zoom.waitForExistence(timeout: 20))
        capture(app, "Fit")
        zoom.tap()
        let area = app.otherElements["Zoom Area"]
        XCTAssertTrue(area.waitForExistence(timeout: 5))
        let out = app.buttons["Zoom Out"]
        XCTAssertFalse(out.isEnabled)
        capture(app, "Zoom controls")
        area.pinch(withScale: 2.5, velocity: 3)
        XCTAssertTrue(out.isEnabled)
        area.swipeLeft()
        capture(app, "Panned")
        let level = try XCTUnwrap(app.staticTexts["Zoom"].value as? String)
        app.buttons["Done"].tap()
        XCTAssertFalse(area.exists)
        capture(app, "Control while zoomed")
        zoom.tap()
        XCTAssertEqual(app.staticTexts["Zoom"].value as? String, level)
        area.pinch(withScale: 0.6, velocity: -2)
        XCTAssertNotEqual(app.staticTexts["Zoom"].value as? String, level)
        app.buttons["Zoom In"].tap()
        app.buttons["Fit Desktop"].tap()
        XCTAssertFalse(area.exists)
        capture(app, "Back to fit")
        zoom.tap()
        XCTAssertFalse(out.isEnabled)
    }

    @MainActor
    private func capture(_ app: XCUIApplication, _ name: String) {
        let attachment = XCTAttachment(screenshot: app.screenshot())
        attachment.name = name
        attachment.lifetime = .keepAlways
        add(attachment)
    }
}
