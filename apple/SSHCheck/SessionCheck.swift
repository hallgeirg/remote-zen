import XCTest

// Only driving the existing private client. No passwords, shell input,
// device settings, changes to hosts or user sessions owned by someone else.
final class SessionCheck: XCTestCase {
    struct Target: Decodable {
        let name: String
        let address: String
    }

    @MainActor func testSavedTerminals() throws {
        continueAfterFailure = false
        let env = ProcessInfo.processInfo.environment
        let payload = try XCTUnwrap(env["MZ_CHECK_TARGETS"].flatMap { Data(base64Encoded: $0) })
        let targets = try JSONDecoder().decode([Target].self, from: payload)
        guard (1...9).contains(targets.count), Set(targets.map(\.name)).count == targets.count,
              targets.allSatisfy({ !$0.name.isEmpty && $0.address.hasSuffix(".ts.net") }) else {
            return XCTFail("Missing or ambiguous target selection")
        }

        let app = XCUIApplication(bundleIdentifier: "no.hallgeirg.mobilzoom")
        // activate() preserves an existing process. Don't interact with any open session.
        app.activate()
        guard app.wait(for: .runningForeground, timeout: 12) else { return XCTFail("Not foreground") }
        let list = app.navigationBars["Mobilzoom"]
        func restoreList() -> Bool {
            if list.waitForExistence(timeout: 2) { return true }
            guard !app.buttons["Disconnect"].exists, !app.secureTextFields.firstMatch.exists,
                  app.buttons["Edit Host…"].exists || app.staticTexts["Pick a host"].exists else { return false }
            let back = app.navigationBars.buttons.element(boundBy: 0)
            guard back.exists, back.isHittable, back.frame.midX < app.frame.width / 3 else { return false }
            back.tap()
            return list.waitForExistence(timeout: 6)
        }
        guard list.waitForExistence(timeout: 4) || restoreList() else { return XCTFail("Host list unavailable") }
        // Give the app's own Tailscale session a chance to load, without tapping any login controls.
        _ = app.staticTexts.matching(NSPredicate(format: "label ==[c] %@", "My devices")).firstMatch
            .waitForExistence(timeout: 6)
        for (i, target) in targets.enumerated() {
            guard app.state == .runningForeground, app.navigationBars["Mobilzoom"].exists,
                  !app.buttons["Disconnect"].exists else { return XCTFail("List no longer active") }
            let name = NSPredicate(format: "label == %@ OR label BEGINSWITH %@", target.name, target.name + ",")
            let button = app.buttons.matching(name).firstMatch
            let cell = app.cells.containing(.staticText, identifier: target.name).firstMatch
            let label = app.staticTexts[target.name]
            func row() -> XCUIElement? {
                [button, cell, label].first { $0.exists && $0.isHittable }
            }
            for up in [true, true, false, false] {
                if row() != nil { break }
                guard app.navigationBars["Mobilzoom"].exists else { break }
                if up { app.swipeUp() } else { app.swipeDown() }
            }
            guard let selected = row() else {
                print("MZ_CHECK index=\(i) result=row_missing")
                continue
            }
            selected.tap()
            let subtitle = app.staticTexts[target.address + " · via Tailscale"]
            guard subtitle.waitForExistence(timeout: 6) else { return XCTFail("Unexpected destination") }
            let terminal = app.buttons.matching(NSPredicate(format: "label == 'Terminal' OR label BEGINSWITH 'Terminal, '")).firstMatch
            guard terminal.waitForExistence(timeout: 4), terminal.isHittable, !app.buttons["Disconnect"].exists else {
                return XCTFail("Terminal action unavailable")
            }
            terminal.tap()
            let disconnect = app.buttons["Disconnect"]
            guard disconnect.waitForExistence(timeout: 6) else { return XCTFail("No new session") }
            let form = app.secureTextFields.firstMatch
            let connected = app.buttons["Upload Files"]
            let failed = app.buttons["Try Again"]
            let ended = app.buttons["Reconnect"]
            let trust = app.buttons["Trust"]
            let predicate = NSPredicate { _, _ in
                form.exists || connected.exists || failed.exists || ended.exists || trust.exists
            }
            let expectation = XCTNSPredicateExpectation(predicate: predicate, object: nil)
            _ = XCTWaiter.wait(for: [expectation], timeout: 15)
            let status: String
            if form.exists && app.buttons["Connect"].exists {
                status = "login_required"
            } else if connected.exists && !form.exists {
                status = "terminal_open"
            } else if failed.exists { status = "failed" }
            else if ended.exists { status = "disconnected" }
            else if trust.exists { status = "trust_prompt" }
            else { status = "unconfirmed" }
            print("MZ_CHECK index=\(i) result=\(status)")
            guard app.state == .runningForeground, disconnect.exists, disconnect.isHittable else {
                return XCTFail("Session controls unavailable")
            }
            disconnect.tap()
            let closed = XCTNSPredicateExpectation(predicate: NSPredicate(format: "exists == false"), object: disconnect)
            guard XCTWaiter.wait(for: [closed], timeout: 5) == .completed else { return XCTFail("Session still active") }
            guard restoreList() else { return XCTFail("List not restored") }
        }
        print("MZ_CHECK completed")
    }
}
