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
        // A reconnection check can start alongside one known, connected terminal.
        // Never close it, activate a different tab or type in a terminal.
        let keepFirst = env["MZ_CHECK_KEEP_FIRST"] == "1"
        let parked = try env["MZ_CHECK_PARKED"].flatMap { Data(base64Encoded: $0) }
            .map { try JSONDecoder().decode([String].self, from: $0) } ?? []
        guard Set(parked).isDisjoint(with: targets.map(\.name)) else { return XCTFail("Ambiguous tab") }
        let original = targets[0].name + " — Terminal"
        if keepFirst && app.state == .notRunning { return XCTFail("Existing client no longer running") }
        app.activate()
        guard app.wait(for: .runningForeground, timeout: 12) else { return XCTFail("Not foreground") }
        let list = app.navigationBars["Mobilzoom"]
        let current = app.navigationBars[original]
        let upload = app.buttons["Upload Files"]
        let disconnect = app.buttons["Disconnect"]
        func originalActive() -> Bool {
            current.exists && current.isHittable && upload.exists && disconnect.exists
        }
        let edit = app.buttons["Edit Host…"]
        let tailscale = app.staticTexts.matching(NSPredicate(format: "label ==[c] %@", "Tailscale")).firstMatch
        func onList() -> Bool {
            if list.exists { return true }
            guard !disconnect.exists, !edit.exists, !app.secureTextFields.firstMatch.exists else { return false }
            return tailscale.exists || app.navigationBars.buttons["Add"].exists || app.cells.count > 1
        }
        func restoreList() -> Bool {
            if onList() { return true }
            if keepFirst {
                guard originalActive() else { return false }
            } else if disconnect.exists {
                // Back from a known, already open tab only. It belongs to a
                // separate host, so it can never match the test's close guard.
                let bar = app.navigationBars.firstMatch
                guard !parked.isEmpty, bar.exists, !app.alerts.firstMatch.exists,
                      !app.sheets.firstMatch.exists, !app.secureTextFields.firstMatch.exists else {
                    print("MZ_STATE protected=true")
                    return false
                }
                let title = bar.identifier
                guard parked.contains(where: { name in
                    ["Terminal", "Desktop"].contains { kind in
                        title == name + " — " + kind || title.hasPrefix(name + " — " + kind + " ")
                    }
                }) else {
                    print("MZ_STATE unrecognized=true")
                    return false
                }
            } else {
                guard !disconnect.exists, !app.secureTextFields.firstMatch.exists,
                      app.buttons["Edit Host…"].exists || app.staticTexts["Pick a host"].exists else { return false }
            }
            let bar = keepFirst ? current : app.navigationBars.firstMatch
            let back = bar.buttons.element(boundBy: 0)
            guard back.exists, back.isHittable, back.frame.midX < app.frame.width / 3 else { return false }
            guard ["Back", "Tilbake", "Mobilzoom"].contains(back.label) || back.identifier == "BackButton" else { return false }
            back.tap()
            let restored = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in onList() }, object: nil)
            if XCTWaiter.wait(for: [restored], timeout: 4) == .completed { return true }
            print("MZ_STATE bars=\(app.navigationBars.count) cells=\(app.cells.count) edit=\(edit.exists) session=\(disconnect.exists) back=\(app.buttons["BackButton"].exists)")
            return false
        }
        func select(_ target: Target) -> Bool {
            let name = NSPredicate(format: "label == %@ OR label BEGINSWITH %@", target.name, target.name + ",")
            let button = app.buttons.matching(name).firstMatch
            let cell = app.cells.containing(.staticText, identifier: target.name).firstMatch
            let label = app.staticTexts[target.name]
            func row() -> XCUIElement? {
                [button, cell, label].first { $0.exists && $0.isHittable }
            }
            for up in [true, true, false, false] {
                if row() != nil { break }
                guard onList() else { break }
                if up { app.swipeUp() } else { app.swipeDown() }
            }
            guard let selected = row() else { return false }
            selected.tap()
            return true
        }
        for (i, target) in targets.enumerated() {
            guard app.state == .runningForeground else { return XCTFail("Client no longer active") }
            let subtitle = app.staticTexts[target.address + " · via Tailscale"]
            if !subtitle.exists || !edit.exists {
                guard restoreList(), !disconnect.exists else { return XCTFail("Host list unavailable") }
                if !select(target) {
                    print("MZ_CHECK index=\(i) result=row_missing")
                    continue
                }
            }
            guard subtitle.waitForExistence(timeout: 6) else { return XCTFail("Unexpected destination") }
            let terminal = app.buttons.matching(NSPredicate(format: "label == 'Terminal' OR label BEGINSWITH 'Terminal, '")).firstMatch
            guard terminal.waitForExistence(timeout: 4), terminal.isHittable, !app.buttons["Disconnect"].exists else {
                return XCTFail("Terminal action unavailable")
            }
            terminal.tap()
            guard disconnect.waitForExistence(timeout: 6) else { return XCTFail("No new session") }
            let expected = target.name + " — Terminal" + (keepFirst && i == 0 ? " 2" : "")
            let opened = app.navigationBars[expected]
            guard opened.waitForExistence(timeout: 4), !keepFirst || !current.exists else {
                return XCTFail("New terminal title not confirmed")
            }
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
            guard app.state == .runningForeground, opened.exists, opened.isHittable,
                  !keepFirst || (expected != original && !current.exists),
                  disconnect.exists, disconnect.isHittable else {
                return XCTFail("Session controls unavailable")
            }
            disconnect.tap()
            let closed = XCTNSPredicateExpectation(predicate: NSPredicate(format: "exists == false"), object: opened)
            guard XCTWaiter.wait(for: [closed], timeout: 5) == .completed else { return XCTFail("Session still active") }
            if keepFirst {
                guard current.waitForExistence(timeout: 5), originalActive() else { return XCTFail("Original tab not visible") }
            } else if i + 1 < targets.count {
                let settled = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in
                    !disconnect.exists && (edit.exists || onList())
                }, object: nil)
                _ = XCTWaiter.wait(for: [settled], timeout: 3)
            }
        }
        print("MZ_CHECK completed")
    }
}
