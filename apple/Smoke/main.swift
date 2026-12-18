// Headless check of the Swift <-> Rust bridge the app uses: built by scripts/smoke-ffi.sh
// against the same generated bindings and static library. Exercises the test VNC server
// (desktop path) and, when RZ_TEST_SSH_* is set (scripts/test-sshd.sh), the SSH path.
import Foundation

final class Desk: DesktopOutput, @unchecked Sendable {
    let lock = NSLock()
    var size: (UInt32, UInt32)?, frames = 0, bytes = 0, clip: String?, closedReason: DisconnectReason?, notices: [DesktopNotice] = []
    func resized(width: UInt32, height: UInt32) { lock.withLock { size = (width, height) } }
    func frame(x: UInt32, y: UInt32, w: UInt32, h: UInt32, bgra: Data) {
        lock.withLock { frames += 1; bytes += bgra.count }
    }
    func frameInPlace(x: UInt32, y: UInt32, w: UInt32, h: UInt32, address: UInt64, stride: UInt32) {
        lock.withLock { frames += 1; bytes += Int(w * h * 4) }
    }
    func clipboard(text: String) { lock.withLock { clip = text } }
    func closed(reason: DisconnectReason) { lock.withLock { closedReason = reason } }
    func displays(displays: [RemoteDisplay], shown: UInt32?) {}
    func notice(notice: DesktopNotice) { lock.withLock { notices.append(notice) } }
}

final class Term: TerminalOutput, @unchecked Sendable {
    let lock = NSLock()
    var text = "", closedReason: String??
    func output(data: Data) { lock.withLock { text += String(decoding: data, as: UTF8.self) } }
    func closed(reason: String?) { lock.withLock { closedReason = .some(reason) } }
}

func wait(_ what: String, _ seconds: Double = 5, _ ok: () -> Bool) {
    let end = Date().addingTimeInterval(seconds)
    while Date() < end { if ok() { print("ok   \(what)"); return }; Thread.sleep(forTimeInterval: 0.02) }
    print("FAIL \(what)"); exit(1)
}

let dir = FileManager.default.temporaryDirectory.appendingPathComponent("rz-smoke-\(getpid())")
let core = Core(dataDir: dir.path)

// Tailnet view & peer matching across FFI (before tailnet starts: empty view, pure matcher works).
core.setLocalDevice(device: LocalDevice(addresses: ["100.64.0.1"], names: ["My Mac"]))
let initialView = core.tailnetView()
wait("empty tailnet view before start") { initialView.peers.isEmpty && initialView.thisDevice == nil && initialView.hidden.isEmpty }
let samplePeer = TailnetPeer(name: "studio", dnsName: "studio.tail123.ts.net", os: "macOS", online: true, ip: "100.64.0.2", mine: true, owner: "")
let sampleHost = Host(id: newHostId(), name: "Studio", address: "studio", tailnet: true, sshEnabled: true, sshPort: 22, sshUser: "", desktop: .vnc, desktopPort: 5900, desktopUser: "")
wait("peerMatchesHost works across FFI") { peerMatchesHost(peer: samplePeer, host: sampleHost) && core.peerForHost(host: sampleHost) == nil }

// Remote OS & SSH login resolution across FFI.
let macVncHost = Host(id: newHostId(), name: "Studio", address: "studio", tailnet: true, sshEnabled: true, sshPort: 22, sshUser: "", desktop: .vnc, desktopPort: 5900, desktopUser: "alice")
wait("remoteOs works across FFI") { core.remoteOs(host: sampleHost) == .linux && core.remoteOs(host: macVncHost) == .mac }
wait("resolveSshLogin works across FFI") {
    resolveSshLogin(host: macVncHost, os: .mac, sshPassword: nil, desktopPassword: "pw") == SshLogin(user: "alice", password: "pw")
}

// Desktop over VNC, against the built-in test server.
let port = try startTestVncServer(port: 0)
let vncHost = Host(id: newHostId(), name: "Test screen", address: "127.0.0.1", tailnet: false, sshEnabled: false,
                   sshPort: 22, sshUser: "", desktop: .vnc, desktopPort: port, desktopUser: "")
try core.saveHost(host: vncHost)
wait("host saved and listed") { core.hosts().contains { $0.id == vncHost.id } }
let d = Desk()
let desktop = try core.openDesktop(host: vncHost, password: nil, sshPassword: nil, width: 1280, height: 800, quality: .adaptive, view: d)
let caps = desktop.capabilities()
wait("desktop capabilities reported") {
    caps.remoteOs == .linux && !caps.macScreenSharing && !caps.resize && caps.commandIsControl && caps.clipboard == .`protocol`
}
wait("desktop side-channel helpers return fallback without SSH") {
    desktop.macMajorVersion() == nil && !desktop.openAppGrid()
}
wait("desktop size reported") { d.lock.withLock { d.size != nil } }
wait("desktop frames arrive") { d.lock.withLock { d.frames > 3 } }
desktop.pointer(x: 100, y: 100, buttons: 1)
desktop.pointer(x: 100, y: 100, buttons: 0)
desktop.key(hidUsage: 0x04, text: "a", down: true)
desktop.key(hidUsage: 0x04, text: "a", down: false)
desktop.setClipboard(text: "hello")
wait("clipboard comes back") { d.lock.withLock { d.clip == "echo: hello" } }
desktop.key(hidUsage: 0xE0, text: nil, down: true)
desktop.key(hidUsage: 0x19, text: "v", down: true)
desktop.key(hidUsage: 0x19, text: "v", down: false)
desktop.key(hidUsage: 0xE0, text: nil, down: false)
// Only a Mac over VNC (clipboard over SSH) reports DesktopNotice.macClipboardNeedsRemoteLogin.
Thread.sleep(forTimeInterval: 0.2)
wait("protocol clipboard sends no notice") { d.lock.withLock { !d.notices.contains(.macClipboardNeedsRemoteLogin) } }
desktop.close()
wait("desktop closes as ended") {
    d.lock.withLock {
        if case .ended = d.closedReason { return true }
        return false
    }
}
print("     \(d.frames) frames, \(d.bytes / 1024) KiB of pixels")

// Terminal over SSH, if a test sshd is up.
let env = ProcessInfo.processInfo.environment
if let addr = env["RZ_TEST_SSH_ADDR"], let user = env["RZ_TEST_SSH_USER"], let keyPath = env["RZ_TEST_SSH_KEY"] {
    let parts = addr.split(separator: ":")
    let key = try String(contentsOfFile: keyPath, encoding: .utf8)
    let h = Host(id: newHostId(), name: "sshd", address: String(parts[0]), tailnet: false, sshEnabled: true,
                 sshPort: UInt16(parts[1])!, sshUser: user, desktop: .none, desktopPort: 0, desktopUser: "")
    let t = Term()
    do {
        _ = try core.openTerminal(host: h, password: nil, privateKey: key, cols: 80, rows: 24, view: t)
        print("FAIL first connection should ask to trust the host key"); exit(1)
    } catch CoreError.UnknownIdentity(let endpoint, let fp) {
        print("ok   unknown host key reported: \(endpoint) \(fp)")
        try core.trust(endpoint: endpoint, fingerprint: fp)
    }
    let term = try core.openTerminal(host: h, password: nil, privateKey: key, cols: 80, rows: 24, view: t)
    term.resize(cols: 120, rows: 40)
    term.write(data: Data("stty size; echo rz-$((40+2))\n".utf8))
    wait("shell answers") { t.lock.withLock { t.text.contains("rz-42") } }
    wait("resize reached the pty") { t.lock.withLock { t.text.contains("40 120") } }
    term.write(data: Data("exit\n".utf8))
    wait("session closes") { t.lock.withLock { t.closedReason != nil } }
} else {
    print("skip terminal (run scripts/test-sshd.sh and export its variables)")
}
try? FileManager.default.removeItem(at: dir)
print("smoke test passed")
