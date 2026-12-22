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
        XCTAssertNil(Tailnet.parse(Data("Tailscale is stopped.".utf8)))
        XCTAssertNil(Tailnet.parse(Data("{}".utf8)))
    }

    func testNothingIsSentToATailscaleAddressOverAnotherNetwork() {
        // Tailscale is up: the call leaves from this Mac's Tailscale address.
        XCTAssertTrue(Tailnet.staysInside("100.64.0.2:8788") { _ in "100.127.0.1" })
        // Tailscale is off, or the device left the tailnet: it would leave by Wi-Fi.
        for wifi in ["192.168.1.20", "10.0.0.5", "100.128.0.1"] {
            XCTAssertFalse(Tailnet.staysInside("100.64.0.2:8788") { _ in wifi }, wifi)
        }
        // No network at all: the call fails by itself. Tests on this Mac never ask.
        XCTAssertTrue(Tailnet.staysInside("100.64.0.2:8788") { _ in nil })
        XCTAssertTrue(Tailnet.staysInside("127.0.0.1:8788") { _ in XCTFail("asked"); return nil })
        XCTAssertTrue(Tailnet.staysInside("not an address") { _ in XCTFail("asked"); return nil })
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
