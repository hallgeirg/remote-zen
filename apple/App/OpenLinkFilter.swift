import Foundation

/// Takes Remote Zen's "open this link" sequence (OSC 7701 ; url BEL, or ending in
/// ESC \) out of terminal output and reports the link.
///
/// The browser helper the core puts on the remote side sends it: programs that want
/// to open a browser there (`gh auth login`, `gcloud auth login`) run `$BROWSER <url>`,
/// and the link comes back here to open on this device.
struct OpenLinkFilter {
    private var carry: [UInt8] = []
    private static let start: [UInt8] = Array("\u{1B}]7701;".utf8)

    /// Returns the output without the sequences, and the links found in it.
    mutating func filter(_ bytes: [UInt8]) -> (out: [UInt8], links: [String]) {
        let input = carry.isEmpty ? bytes : carry + bytes
        carry = []
        var out: [UInt8] = []
        out.reserveCapacity(input.count)
        var links: [String] = []
        var i = 0
        scan: while i < input.count {
            if input[i] == 0x1B {
                // Does the start marker begin here (or could it, past the end)?
                var k = 0
                while k < Self.start.count, i + k < input.count, input[i + k] == Self.start[k] { k += 1 }
                if i + k == input.count && k < Self.start.count { carry = Array(input[i...]); break scan }
                if k == Self.start.count {
                    var j = i + k
                    while j < input.count, input[j] != 0x07, input[j] != 0x1B, j - i < 4096 { j += 1 }
                    if j == input.count && j - i < 4096 { carry = Array(input[i...]); break scan }
                    if j < input.count, input[j] == 0x07 || input[j] == 0x1B {
                        var end = j + 1
                        if input[j] == 0x1B {
                            if end == input.count { carry = Array(input[i...]); break scan }
                            if input[end] == 0x5C { end += 1 }
                        }
                        if let s = String(bytes: input[(i + k)..<j], encoding: .utf8) { links.append(s) }
                        i = end
                        continue scan
                    }
                }
            }
            out.append(input[i])
            i += 1
        }
        return (out, links)
    }
}
