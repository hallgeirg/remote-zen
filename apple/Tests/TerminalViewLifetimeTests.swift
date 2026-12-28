import XCTest
@testable import RemoteZen

/// A terminal's view must be freed when its session is over. SwiftTerm's iOS view is kept
/// by its own display link until that is invalidated, and the screen and the scrollback
/// stay in memory with it.
@MainActor
final class TerminalViewLifetimeTests: XCTestCase {
    /// Runs the main queue until `done`, for two seconds at most: the view is let go of
    /// there, and SwiftTerm holds on to a new view for a moment to draw it.
    private func waitUntil(_ done: () -> Bool) {
        let deadline = Date().addingTimeInterval(2)
        while !done(), Date() < deadline {
            RunLoop.current.run(until: Date().addingTimeInterval(0.01))
        }
    }

    func testViewIsFreedWithItsController() {
        weak var view: UIView?
        autoreleasepool {
            let controller = TerminalController()
            view = controller.terminalView()
        }
        waitUntil { view == nil }
        XCTAssertNil(view, "the view of a session that is gone is still in memory")
    }

    /// The core holds the controller until the session is over, and lets go of it on a
    /// thread of its own.
    func testViewIsFreedWhenItsControllerGoesOnAnotherThread() {
        weak var view: UIView?
        let dropped = expectation(description: "the controller is let go of")
        autoreleasepool {
            var controller: TerminalController? = TerminalController()
            view = controller?.terminalView()
            let last = Unmanaged.passRetained(controller!)
            controller = nil
            DispatchQueue.global().async {
                last.release()
                dropped.fulfill()
            }
        }
        wait(for: [dropped], timeout: 2)
        waitUntil { view == nil }
        XCTAssertNil(view, "the view of a session that is gone is still in memory")
    }

    /// Closing the tab frees the view even while the session's own objects are still around.
    func testViewIsFreedWhenTheTabIsClosed() {
        let host = Host(
            id: "test-host-id",
            name: "Studio",
            address: "studio.local",
            tailnet: false,
            sshEnabled: true,
            sshPort: 22,
            sshUser: "alice",
            desktop: .vnc,
            desktopPort: 5900,
            desktopUser: "bob"
        )
        let session = SessionModel(host: host, kind: .terminal, model: AppModel())
        let controller = TerminalController()
        session.phase = .terminal(controller)
        weak var view: UIView?
        autoreleasepool { view = controller.terminalView() }
        XCTAssertNotNil(view)

        withExtendedLifetime((session, controller)) {
            session.close()
            waitUntil { view == nil }
            XCTAssertNil(view, "the view of a closed tab is still in memory")
        }
    }
}
