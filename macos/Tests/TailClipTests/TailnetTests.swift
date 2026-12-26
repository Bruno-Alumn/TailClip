import XCTest
@testable import TailClip

/// What TailClip asks Tailscale's command line tool, without starting the real one.
final class TailnetTests: XCTestCase {
    func testAToolThatHangsIsGivenUpOn() {
        let started = Date()
        XCTAssertNil(Tailnet.run("/bin/sleep", ["30"], timeout: 0.3))
        XCTAssertLessThan(Date().timeIntervalSince(started), 5)
        XCTAssertEqual(Tailnet.run("/bin/echo", ["hello"]), Data("hello\n".utf8))
        XCTAssertNil(Tailnet.run("/usr/bin/false", []))
        XCTAssertNil(Tailnet.run("/nowhere/tailscale", ["status"]))
    }

    func testTheToolIsToldThatItIsOne() {
        XCTAssertEqual(Tailnet.run("/bin/sh", ["-c", "echo $TAILSCALE_BE_CLI$HOME"], Tailnet.asCLI), Data("1\(NSHomeDirectory())\n".utf8))
    }

    func testOnlyOnlineDevicesOfTheSameUserCount() {
        let json = """
        {"Self":{"UserID":1,"HostName":"here","TailscaleIPs":["fd7a::1","100.64.0.1"]},"Peer":{
            "a":{"UserID":1,"HostName":"phone","TailscaleIPs":["100.64.0.2"],"Online":true},
            "b":{"UserID":1,"HostName":"off","TailscaleIPs":["100.64.0.3"],"Online":false},
            "c":{"UserID":2,"HostName":"someone else's","TailscaleIPs":["100.64.0.4"],"Online":true}}}
        """
        let status = Tailnet.parse(Data(json.utf8))
        XCTAssertEqual(status?.selfIP, "100.64.0.1")
        XCTAssertEqual(status?.online.map(\.0), ["100.64.0.2"])
        XCTAssertEqual(status?.others, ["100.64.0.4"])
        XCTAssertNil(Tailnet.parse(Data("Tailscale is stopped.".utf8)))
        XCTAssertNil(Tailnet.parse(Data("{}".utf8)))
    }

    func testNothingIsSentToATailscaleAddressOverAnotherNetwork() {
        let peer = "100.64.0.2:8788", me = { Optional("100.64.0.1") }
        // Tailscale is up: the call leaves from this Mac's Tailscale address.
        XCTAssertTrue(Tailnet.staysInside(peer, me: me) { _ in "100.64.0.1" })
        // Tailscale is off, or the device left the tailnet: it would leave by Wi-Fi, or by a
        // mobile network, which can use the same range.
        for other in ["192.168.1.20", "10.0.0.5", "100.128.0.1", "100.100.1.1"] {
            XCTAssertFalse(Tailnet.staysInside(peer, me: me) { _ in other }, other)
            XCTAssertFalse(Tailnet.staysInside(peer, me: { nil }) { _ in other }, other)
        }
        // No network at all: the call fails by itself. Tests on this Mac never ask.
        XCTAssertTrue(Tailnet.staysInside(peer, me: me) { _ in nil })
        XCTAssertTrue(Tailnet.staysInside("127.0.0.1:8788", me: me) { _ in XCTFail("asked"); return nil })
        XCTAssertTrue(Tailnet.staysInside("not an address", me: me) { _ in XCTFail("asked"); return nil })
        // The system's own answer, for an address that is always there.
        XCTAssertEqual(Tailnet.sentFrom("127.0.0.1"), "127.0.0.1")
        XCTAssertNil(Tailnet.sentFrom("nonsense"))
    }

    func testTailscaleInstalledWhileTailClipRunsIsFound() throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("tailclip-test-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let tool = dir.appendingPathComponent("tailscale").path
        XCTAssertNil(Tailnet.firstTool(in: ["/nowhere/tailscale", tool]))
        FileManager.default.createFile(atPath: tool, contents: Data("#!/bin/sh\n".utf8), attributes: [.posixPermissions: 0o755])
        XCTAssertEqual(Tailnet.firstTool(in: ["/nowhere/tailscale", tool]), tool)
    }
}
