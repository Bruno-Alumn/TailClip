import XCTest
@testable import TailClip

/// The whole way from a release to the new app in the old one's place, with made-up apps in a
/// folder of their own.
final class UpdaterTests: XCTestCase {
    private var dir: URL!

    override func setUpWithError() throws {
        dir = FileManager.default.temporaryDirectory.appendingPathComponent("tailclip-update-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    }

    override func tearDown() { try? FileManager.default.removeItem(at: dir) }

    @discardableResult private func run(_ tool: String, _ args: String...) throws -> Int32 {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: tool)
        p.arguments = args
        p.standardOutput = FileHandle.nullDevice
        p.standardError = FileHandle.nullDevice
        try p.run()
        p.waitUntilExit()
        return p.terminationStatus
    }

    private func app(_ version: String, in folder: String, id: String = "test.tailclip") throws -> URL {
        let app = dir.appendingPathComponent(folder).appendingPathComponent("TailClip.app")
        let bin = app.appendingPathComponent("Contents/MacOS")
        try FileManager.default.createDirectory(at: bin, withIntermediateDirectories: true)
        try FileManager.default.copyItem(atPath: "/usr/bin/true", toPath: bin.appendingPathComponent("TailClip").path)
        let info: NSDictionary = ["CFBundleIdentifier": id, "CFBundleExecutable": "TailClip", "CFBundleShortVersionString": version, "CFBundlePackageType": "APPL"]
        try info.write(to: app.appendingPathComponent("Contents/Info.plist"))
        XCTAssertEqual(try run("/usr/bin/codesign", "--force", "--sign", "-", app.path), 0)
        return app
    }

    private func release(_ version: String, of app: URL, damaged: Bool = false) throws -> Release {
        let dmg = dir.appendingPathComponent("TailClip-\(version).dmg")
        // `hdiutil create`, which the real one is made with, takes 5 seconds.
        XCTAssertEqual(try run("/usr/bin/hdiutil", "makehybrid", "-quiet", "-hfs", "-hfs-volume-name", "TailClip test", "-o", dmg.path, app.deletingLastPathComponent().path), 0)
        let sums = dir.appendingPathComponent("SHA256SUMS-\(version)")
        let sha = damaged ? String(repeating: "0", count: 64) : try Data(contentsOf: dmg).sha256Hex
        try "\(String(repeating: "1", count: 64))  other.apk\n\(sha)  \(dmg.lastPathComponent)\n".write(to: sums, atomically: true, encoding: .utf8)
        let answer: [String: Any] = ["tag_name": "v\(version)", "assets": [["name": dmg.lastPathComponent, "browser_download_url": dmg.absoluteString],
                                                                          ["name": "SHA256SUMS", "browser_download_url": sums.absoluteString]]]
        return try XCTUnwrap(Release(github: JSONSerialization.data(withJSONObject: answer), home: "file://"))
    }

    private func version(of app: URL) -> String? {
        NSDictionary(contentsOf: app.appendingPathComponent("Contents/Info.plist"))?["CFBundleShortVersionString"] as? String
    }

    private func attempt(_ updater: Updater, _ release: Release) async -> Updater.Problem? {
        do { try await updater.install(release); return nil } catch { return error as? Updater.Problem }
    }

    func testTheNewAppTakesTheOldOnesPlace() async throws {
        let installed = try app("1.0.0", in: "installed")
        let updater = Updater(app: installed, requirement: "identifier \"test.tailclip\"", current: "1.0.0")
        let new = try release("1.10.0", of: app("1.10.0", in: "new"))
        XCTAssertTrue(new.isNewer(than: "1.9.3"))
        XCTAssertFalse(new.isNewer(than: "1.10.0"))
        let problem = await attempt(updater, new)
        XCTAssertNil(problem)
        XCTAssertEqual(version(of: installed), "1.10.0")
        // Not --strict: the quick image above adds Finder details that it minds.
        XCTAssertEqual(try run("/usr/bin/codesign", "--verify", installed.path), 0)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: installed.deletingLastPathComponent().path), ["TailClip.app"])
    }

    /// Whatever is wrong with an update, the installed app stays.
    func testWhatIsNotTheRealThingIsNotInstalled() async throws {
        let installed = try app("1.0.0", in: "installed")
        let updater = Updater(app: installed, requirement: "identifier \"test.tailclip\"", current: "1.0.0")
        let other = try release("1.1.0", of: app("1.1.0", in: "other", id: "test.other"))
        let changed = try app("1.2.0", in: "changed")
        try Data("x".utf8).write(to: changed.appendingPathComponent("Contents/MacOS/extra"))
        try NSDictionary(dictionary: ["CFBundleIdentifier": "test.tailclip", "CFBundleExecutable": "TailClip", "CFBundleShortVersionString": "9.0.0"])
            .write(to: changed.appendingPathComponent("Contents/Info.plist"))
        let wrong = [other, try release("1.2.0", of: changed), try release("1.3.0", of: app("0.9.0", in: "older")),
                     try release("1.4.0", of: app("1.4.0", in: "damaged"), damaged: true)]
        async let a = attempt(updater, wrong[0])
        async let b = attempt(updater, wrong[1])
        async let c = attempt(updater, wrong[2])
        async let d = attempt(updater, wrong[3])
        let problems = await [a, b, c, d]
        XCTAssertEqual(problems, [.signature, .signature, .version, .checksum])
        XCTAssertEqual(version(of: installed), "1.0.0")
    }

    /// The newest release on GitHub, the way the app gets it, in the place of a made-up older
    /// one. Downloads several MB, so only on request: TAILCLIP_UPDATE_TEAM=<Team ID> swift test
    func testTheRealRelease() async throws {
        guard let team = ProcessInfo.processInfo.environment["TAILCLIP_UPDATE_TEAM"] else { throw XCTSkip("set TAILCLIP_UPDATE_TEAM") }
        let (answer, _) = try await URLSession.shared.data(from: Release.latest)
        let release = try XCTUnwrap(Release(github: answer))
        let installed = try app("0.0.1", in: "installed")
        func updater(_ team: String) -> Updater {
            Updater(app: installed, requirement: "anchor apple generic and identifier \"io.github.brunoalumn.tailclip\" and certificate leaf[subject.OU] = \"\(team)\"", current: "0.0.1")
        }
        let someoneElses = await attempt(updater("ABCDE12345"), release)
        XCTAssertEqual(someoneElses, .signature)
        XCTAssertEqual(version(of: installed), "0.0.1")
        let problem = await attempt(updater(team), release)
        XCTAssertNil(problem)
        XCTAssertEqual(version(of: installed), release.version)
        XCTAssertEqual(try run("/usr/sbin/spctl", "-a", installed.path), 0)
    }

    func testOnlyThisProjectsReleasesCount() throws {
        func answer(_ url: String) throws -> Data {
            try JSONSerialization.data(withJSONObject: ["tag_name": "v1.0.0", "assets": [["name": "TailClip-1.0.0.dmg", "browser_download_url": url]]])
        }
        let ours = Release(github: try answer("https://github.com/Bruno-Alumn/TailClip/releases/download/v1.0.0/TailClip-1.0.0.dmg"))
        XCTAssertEqual(ours?.version, "1.0.0")
        XCTAssertNil(ours?.sums)
        XCTAssertNil(Release(github: try answer("https://github.com/someone/else/releases/download/v1.0.0/TailClip-1.0.0.dmg")))
        XCTAssertNil(Release(github: Data("{}".utf8)))
    }

    func testAnUpdateInstallsItselfOnceAndOnlyWhileNobodyIsThere() {
        XCTAssertTrue(Updater.mayStartAlone("0.11.0", tried: nil, offline: nil, unused: 300))
        XCTAssertTrue(Updater.mayStartAlone("0.11.0", tried: "0.10.0", offline: 3600, unused: 900))
        XCTAssertFalse(Updater.mayStartAlone("0.11.0", tried: nil, offline: nil, unused: 299), "someone is using the Mac")
        XCTAssertFalse(Updater.mayStartAlone("0.11.0", tried: "0.11.0", offline: nil, unused: 900), "it didn't work before")
        XCTAssertFalse(Updater.mayStartAlone("0.11.0", tried: nil, offline: 60, unused: 900), "the download just broke off")
    }

    func testChecksumsAreFoundByName() {
        let a = String(repeating: "a", count: 64), b = String(repeating: "B", count: 64)
        let list = "\(a)  TailClip-1.0.0.dmg.old\n\(b) *TailClip-1.0.0.dmg\nshort  x\n"
        XCTAssertEqual(Updater.checksum(of: "TailClip-1.0.0.dmg", in: list), b.lowercased())
        XCTAssertNil(Updater.checksum(of: "x", in: list))
        XCTAssertNil(Updater.checksum(of: "TailClip-2.0.0.dmg", in: list))
    }
}
