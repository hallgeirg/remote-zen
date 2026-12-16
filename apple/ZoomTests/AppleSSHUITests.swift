import XCTest

#if targetEnvironment(simulator)
/// A disposable fixture with no Tailscale login, live host or password.
final class AppleSSHUITests: XCTestCase {
    @MainActor
    private func login(_ kind: String) -> XCUIApplication {
        continueAfterFailure = false
        let app = XCUIApplication()
        app.launchEnvironment["RZ_AUTOTEST"] = "ssh-login-form"
        app.launchEnvironment["RZ_AUTOTEST_KIND"] = kind
        app.launch()
        XCTAssertTrue(app.wait(for: .runningForeground, timeout: 20))
        let terminal = app.buttons["Open Terminal"]
        XCTAssertTrue(terminal.waitForExistence(timeout: 20))
        XCTAssertTrue(terminal.isHittable)
        terminal.tap()
        XCTAssertTrue(app.textFields["User"].waitForExistence(timeout: 10))
        XCTAssertFalse(app.buttons["Connect"].isEnabled)
        return app
    }

    @MainActor
    func testOrdinaryServerKeepsThePasswordForm() {
        let app = login("ordinary")
        XCTAssertTrue(app.secureTextFields["Password"].exists)
    }

    @MainActor
    func testTailscaleSSHOnlyAsksForAnAccount() {
        let app = login("tailscale")
        XCTAssertFalse(app.secureTextFields.firstMatch.exists)
        XCTAssertTrue(app.staticTexts["Tailscale verifies your identity. Enter your username on this computer."].exists)
    }
}
#endif
