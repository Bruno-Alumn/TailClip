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

    /// The same addresses are in core/src/lib.rs and PeerNodeTest.kt.
    func testOnlyATailscaleAddressAndAPortIsAnotherDevices() {
        for good in ["100.64.0.1:8788", "100.127.255.254:1", "100.100.1.2:65535", "127.0.0.1:8788", "127.0.0.2:9"] { XCTAssertTrue(Tailnet.isPeerAddress(good), good) }
        for bad in [
            "", ":", "100.64.0.1", "100.64.0.1:", "100.64.0.1:0", "100.64.0.1:65536", "100.64.0.1:+80", "100.64.0.1:-7", "100.64.0.1:08788", "100.64.0.1:8788 ",
            " 100.64.0.1:8788", "100.64.0.1:8788\n", "100.64.0.1:٨٧٨٨", "100.64.0.+1:8788", "100.64.0.01:8788", "100.64.1:8788", "100.64.0.1.1:8788", "100.64.0.256:8788",
            "100.64.0.1:8788@example.com", "100.64.0.1:8788/x", "100.64.0.1:8788?x", "100.64.0.1:8788#x", "100.64.0.1:80:80", "a@100.64.0.1:8788",
            "example.com:8788", "phone.tail1234.ts.net:8788", "localhost:8788", "192.168.1.9:8788", "10.0.0.5:8788", "8.8.8.8:80", "0.0.0.0:8788", "169.254.169.254:80",
            "100.63.255.255:8788", "100.128.0.1:8788", "[::1]:8788", "[fd7a:115c:a1e0::2]:8788", "1681915905:8788", "0x64.64.0.1:8788",
        ] {
            XCTAssertFalse(Tailnet.isPeerAddress(bad), bad)
            XCTAssertFalse(Tailnet.mayCall(bad), bad)
        }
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

    func testAHubIsOnlyCalledThroughTailscaleIfThatIsWhereItIs() {
        let on = { Optional("100.64.0.1") }, off: () -> String? = { nil }
        func stays(_ host: String, _ found: String..., me: () -> String?, from: String?) -> Bool { Tailnet.hubStaysInside(host, found: found, me: me) { _ in from } }
        for host in ["100.64.0.9", "hub", "hub.tail1234.ts.net", "HUB.tail1234.TS.net."] {
            XCTAssertTrue(stays(host, "100.64.0.9", me: on, from: "100.64.0.1"), host)
            XCTAssertFalse(stays(host, "100.64.0.9", me: off, from: "192.168.1.20"), host)
        }
        XCTAssertTrue(stays("hub.tail1234.ts.net", "100.64.0.9", "fd7a:115c:a1e0::9", me: on, from: "100.64.0.1"))
        XCTAssertFalse(stays("fd7a:115c:a1e0::9", "fd7a:115c:a1e0::9", me: off, from: nil))
        // A name of Tailscale's that leads somewhere else is not that hub.
        XCTAssertFalse(stays("hub.tail1234.ts.net", "192.168.1.5", me: on, from: "100.64.0.1"))
        XCTAssertFalse(stays("hub.tail1234.ts.net.", "100.64.0.9", "203.0.113.5", me: on, from: "100.64.0.1"))
        // On the home network it is called as ever.
        XCTAssertTrue(stays("192.168.1.5", "192.168.1.5", me: off, from: "192.168.1.20"))
        XCTAssertTrue(stays("server.local", "10.0.0.5", "fe80::1%en0", me: off, from: "10.0.0.2"))
        XCTAssertFalse(stays("nowhere", me: on, from: "100.64.0.1"))
        XCTAssertEqual(Tailnet.addresses(of: "127.0.0.1"), ["127.0.0.1"])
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
