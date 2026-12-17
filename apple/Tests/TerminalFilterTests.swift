import XCTest
@testable import RemoteZen

final class KittyKeyFilterTests: XCTestCase {
    private func bytes(_ s: String) -> [UInt8] { Array(s.utf8) }

    func testDropsKittyKeyboardSequencesAndKeepsTheRest() {
        var filter = KittyKeyFilter()
        let out = filter.filter(bytes("a\u{1B}[>1ub\u{1B}[<uc\u{1B}[31md"))
        XCTAssertEqual(out, bytes("abc\u{1B}[31md"))
    }

    func testDropsASequenceCutAcrossChunks() {
        var filter = KittyKeyFilter()
        XCTAssertEqual(filter.filter(bytes("ab\u{1B}[")), bytes("ab"))
        XCTAssertEqual(filter.filter(bytes("?u") + bytes("cd")), bytes("cd"))
    }
}

final class OpenLinkFilterTests: XCTestCase {
    private func bytes(_ s: String) -> [UInt8] { Array(s.utf8) }

    func testTakesOutALinkEndingInBEL() {
        var filter = OpenLinkFilter()
        let (out, links) = filter.filter(bytes("a\u{1B}]7701;https://example.com/login\u{07}b"))
        XCTAssertEqual(out, bytes("ab"))
        XCTAssertEqual(links, ["https://example.com/login"])
    }

    func testTakesOutALinkWhoseStringTerminatorIsCutAcrossChunks() {
        var filter = OpenLinkFilter()
        let first = filter.filter(bytes("x\u{1B}]7701;https://a.example\u{1B}"))
        XCTAssertEqual(first.out, bytes("x"))
        XCTAssertEqual(first.links, [])
        let second = filter.filter(bytes("\\y"))
        XCTAssertEqual(second.out, bytes("y"))
        XCTAssertEqual(second.links, ["https://a.example"])
    }
}
