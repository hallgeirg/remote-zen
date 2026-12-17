import XCTest
@testable import RemoteZen

final class SessionModelTests: XCTestCase {
    @MainActor
    private func makeSession(
        kind: SessionKind = .desktop,
        sshEnabled: Bool = true,
        sshUser: String = "alice",
        desktop: DesktopKind = .vnc,
        desktopUser: String = "bob"
    ) -> SessionModel {
        let host = Host(
            id: "test-host-id",
            name: "Studio",
            address: "studio.local",
            tailnet: false,
            sshEnabled: sshEnabled,
            sshPort: 22,
            sshUser: sshUser,
            desktop: desktop,
            desktopPort: 5900,
            desktopUser: desktopUser
        )
        return SessionModel(host: host, kind: kind, model: AppModel())
    }

    private func makeDisplay(
        id: UInt32,
        main: Bool = false,
        x: Int32 = 0,
        y: Int32 = 0,
        width: UInt32 = 1920,
        height: UInt32 = 1080,
        fbX: Int32 = 0,
        fbY: Int32 = 0,
        scale: Double = 1.0
    ) -> RemoteDisplay {
        RemoteDisplay(
            id: id,
            main: main,
            x: x,
            y: y,
            width: width,
            height: height,
            fbX: fbX,
            fbY: fbY,
            scale: scale
        )
    }

    @MainActor
    func testOrderedDisplaysSortsLeftToRightThenTopToBottom() {
        let session = makeSession()
        let right = makeDisplay(id: 30, x: 2560, y: 0)
        let centerBottom = makeDisplay(id: 21, x: 0, y: 1080)
        let left = makeDisplay(id: 10, x: -1920, y: 200)
        let centerTop = makeDisplay(id: 20, main: true, x: 0, y: 0)

        session.displays = [right, centerBottom, left, centerTop]

        XCTAssertEqual(session.orderedDisplays.map(\.id), [10, 20, 21, 30])
    }

    @MainActor
    func testPointsScalesRetinaAndClampsInvalidScales() {
        let session = makeSession()

        let standard = makeDisplay(id: 1, width: 1920, height: 1080, scale: 1.0)
        XCTAssertEqual(session.points(standard), CGSize(width: 1920, height: 1080))

        let retina = makeDisplay(id: 2, width: 5120, height: 2880, scale: 2.0)
        XCTAssertEqual(session.points(retina), CGSize(width: 2560, height: 1440))

        let fractional = makeDisplay(id: 3, width: 3000, height: 2000, scale: 1.5)
        XCTAssertEqual(session.points(fractional).width, 2000, accuracy: 0.001)
        XCTAssertEqual(session.points(fractional).height, 4000.0 / 3.0, accuracy: 0.001)

        // Scale values below 1 (including 0 and negative) fall back to 1x pixels.
        for badScale in [0.0, 0.5, -2.0] {
            let d = makeDisplay(id: 4, width: 1920, height: 1080, scale: badScale)
            XCTAssertEqual(session.points(d), CGSize(width: 1920, height: 1080))
        }
    }

    @MainActor
    func testDisplayTitleUsesOrderedPositionAndRoundedPoints() {
        let session = makeSession()
        let right = makeDisplay(id: 2, x: 2560, y: 0, width: 1920, height: 1080, scale: 1.0)
        let leftRetina = makeDisplay(id: 1, main: true, x: 0, y: 0, width: 5120, height: 2880, scale: 2.0)
        let oddWidth = makeDisplay(id: 3, x: 4480, y: 0, width: 2561, height: 1441, scale: 2.0)

        // Intentionally unsorted input order.
        session.displays = [oddWidth, right, leftRetina]

        XCTAssertEqual(session.displayTitle(leftRetina), "Display 1: 2560 x 1440")
        XCTAssertEqual(session.displayTitle(right), "Display 2: 1920 x 1080")
        XCTAssertEqual(session.displayTitle(oddWidth), "Display 3: 1281 x 721")

        // Unknown display falls back to Display 1.
        let unknown = makeDisplay(id: 99, width: 1280, height: 720, scale: 1.0)
        XCTAssertEqual(session.displayTitle(unknown), "Display 1: 1280 x 720")
    }

    @MainActor
    func testAllDisplaysTitleReflectsDisplayCount() {
        let session = makeSession()
        let d1 = makeDisplay(id: 1, x: 0)
        let d2 = makeDisplay(id: 2, x: 1920)
        let d3 = makeDisplay(id: 3, x: 3840)

        session.displays = []
        XCTAssertEqual(session.allDisplaysTitle, "All Displays")

        session.displays = [d1]
        XCTAssertEqual(session.allDisplaysTitle, "All Displays")

        session.displays = [d1, d2]
        XCTAssertEqual(session.allDisplaysTitle, "Both Displays")

        session.displays = [d1, d2, d3]
        XCTAssertEqual(session.allDisplaysTitle, "All Displays")
    }

    @MainActor
    func testDisplayChoiceReflectsShownDisplayAndSeparateMode() {
        let session = makeSession()

        XCTAssertEqual(session.displayChoice, .all)

        session.shownDisplay = 42
        XCTAssertEqual(session.displayChoice, .one(42))

        session.separate = true
        XCTAssertEqual(session.displayChoice, .separate)

        session.shownDisplay = nil
        XCTAssertEqual(session.displayChoice, .separate)

        session.separate = false
        XCTAssertEqual(session.displayChoice, .all)

        let choices: Set<SessionModel.DisplayChoice> = [.all, .one(1), .one(2), .separate]
        XCTAssertEqual(choices.count, 4)
    }

    @MainActor
    func testAppsTitleFollowsMacMajorVersion() {
        let session = makeSession()

        XCTAssertEqual(session.appsTitle, "Apps")

        session.macMajor = 15
        XCTAssertEqual(session.appsTitle, "Launchpad")

        session.macMajor = 25
        XCTAssertEqual(session.appsTitle, "Launchpad")

        session.macMajor = 26
        XCTAssertEqual(session.appsTitle, "Apps")

        session.macMajor = 27
        XCTAssertEqual(session.appsTitle, "Apps")
    }

    @MainActor
    func testKeychainKeyUserAndCanUploadForIdlePhases() {
        let terminal = makeSession(kind: .terminal, sshUser: "termuser", desktopUser: "deskuser")
        XCTAssertEqual(terminal.keychainKey, "test-host-id.ssh")
        XCTAssertEqual(terminal.user, "termuser")
        XCTAssertFalse(terminal.canUpload)

        let desktop = makeSession(kind: .desktop, sshUser: "termuser", desktopUser: "deskuser")
        XCTAssertEqual(desktop.keychainKey, "test-host-id.desktop")
        XCTAssertEqual(desktop.user, "deskuser")
        XCTAssertFalse(desktop.canUpload)

        desktop.phase = .needsLogin(nil)
        XCTAssertFalse(desktop.canUpload)
        desktop.phase = .failed("offline")
        XCTAssertFalse(desktop.canUpload)
        desktop.phase = .ended(nil)
        XCTAssertFalse(desktop.canUpload)
    }

    func testUploadReporterForwardsProgress() {
        var updates: [(UInt64, UInt64)] = []
        let reporter = UploadReporter { sent, total in
            updates.append((sent, total))
        }
        reporter.progress(sent: 0, total: 100)
        reporter.progress(sent: 50, total: 100)
        reporter.progress(sent: 100, total: 100)

        XCTAssertEqual(updates.count, 3)
        XCTAssertEqual(updates[0].0, 0)
        XCTAssertEqual(updates[0].1, 100)
        XCTAssertEqual(updates[1].0, 50)
        XCTAssertEqual(updates[2].0, 100)
    }
}
