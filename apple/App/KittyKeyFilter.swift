/// Removes the kitty keyboard protocol's escape sequences (CSI > 1 u to turn it on,
/// CSI < u to turn it off, CSI ? u to ask, CSI = 1 u to set) from terminal output.
///
/// SwiftTerm 1.11 doesn't know them and takes them for CSI u, "restore cursor": the
/// cursor jumps back to an old position and later output overwrites old lines
/// (Claude Code's installer left "…y installed!" and "Next: Run claude" behind).
/// Without them, programs keep the ordinary keyboard mode, as in Terminal.app.
struct KittyKeyFilter {
    /// The start of an escape sequence cut off at the end of the last chunk.
    private var carry: [UInt8] = []

    mutating func filter(_ bytes: [UInt8]) -> [UInt8] {
        let input = carry.isEmpty ? bytes : carry + bytes
        carry = []
        var out: [UInt8] = []
        out.reserveCapacity(input.count)
        var i = 0
        scan: while i < input.count {
            if input[i] == 0x1B {
                // ESC [ then one of < > = ? then parameters (digits ; :) then u.
                var j = i + 1
                if j == input.count { carry = Array(input[i...]); break scan }
                if input[j] == 0x5B {
                    j += 1
                    if j == input.count { carry = Array(input[i...]); break scan }
                    if [0x3C, 0x3E, 0x3D, 0x3F].contains(input[j]) {
                        j += 1
                        while j < input.count, (0x30...0x3B).contains(input[j]), j - i < 32 { j += 1 }
                        if j == input.count {
                            carry = Array(input[i...])
                            break scan
                        }
                        if input[j] == 0x75 { // u: drop the whole sequence
                            i = j + 1
                            continue scan
                        }
                    }
                }
            }
            out.append(input[i])
            i += 1
        }
        return out
    }
}
