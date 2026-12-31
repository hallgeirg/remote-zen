import XCTest
@testable import RemoteZen

/// The terminal view must paint over what it drew before: iOS can hand it a drawing
/// buffer that still holds the last screen.
@MainActor
final class TerminalViewDrawingTests: XCTestCase {
    private let size = CGSize(width: 400, height: 600)

    /// Shows each screen in turn on one terminal and draws them all into the same image.
    private func image(ofScreens screens: String...) -> Data? {
        let view = RZTerminalView(frame: CGRect(origin: .zero, size: size))
        // Or the view stays in memory after the test (see TerminalViewLifetimeTests).
        defer { view.updateUiClosed() }
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        format.opaque = true
        let image = UIGraphicsImageRenderer(size: size, format: format).image { context in
            for screen in screens {
                // Clear the terminal, then write from the top left corner.
                view.feed(byteArray: ArraySlice(("\u{1B}[2J\u{1B}[H" + screen).utf8))
                context.cgContext.saveGState()
                view.draw(CGRect(origin: .zero, size: size))
                context.cgContext.restoreGState()
            }
        }
        return image.pngData()
    }

    func testDrawingErasesThePreviousScreen() throws {
        let first = "the first screen\r\nhas two lines of text"
        let second = "something else"
        let secondOnly = try XCTUnwrap(image(ofScreens: second))
        XCTAssertNotEqual(image(ofScreens: first), secondOnly, "the text itself isn't drawn")
        XCTAssertEqual(image(ofScreens: first, second), secondOnly, "text from the first screen is left behind")
    }

    func testReverseVideoPaintsABackground() throws {
        let plain = try XCTUnwrap(image(ofScreens: "    "))
        XCTAssertNotEqual(image(ofScreens: "\u{1B}[7m    \u{1B}[0m"), plain)
    }
}
