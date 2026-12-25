import AppKit
import CryptoKit
import Security

/// A newer TailClip on GitHub: its disk image and the list of checksums it was released with.
struct Release: Equatable, Sendable {
    var version: String
    var dmg: URL
    var sums: URL

    static let home = URL(string: "https://github.com/Bruno-Alumn/TailClip/releases/")!
    /// The newest release's checksums, which name every file in it. Unlike GitHub's API this
    /// isn't limited to 60 answers an hour for a whole network.
    static let latest = home.appendingPathComponent("latest/download/SHA256SUMS")

    /// The release whose checksums these are. Nil if there is no Mac app in it (yet). The
    /// addresses are made here: only ever this project's.
    init?(sums list: String, home: URL = Release.home) {
        for line in list.split(whereSeparator: \.isNewline) {
            guard let name = line.split(whereSeparator: { $0 == " " || $0 == "*" }).last, name.hasPrefix("TailClip-"), name.hasSuffix(".dmg") else { continue }
            let v = name.dropFirst("TailClip-".count).dropLast(".dmg".count)
            guard !v.isEmpty, v.split(separator: ".", omittingEmptySubsequences: false).allSatisfy({ !$0.isEmpty && $0.allSatisfy { $0.isASCII && $0.isNumber } }) else { continue }
            version = String(v)
            let folder = home.appendingPathComponent("download/v\(v)")
            dmg = folder.appendingPathComponent(String(name))
            sums = folder.appendingPathComponent("SHA256SUMS")
            return
        }
        return nil
    }

    func isNewer(than current: String) -> Bool { version.compare(current, options: .numeric) == .orderedDescending }
}

/// Puts a newer TailClip in the place of the running one: downloads the disk image, checks it
/// against the release's checksums, and checks that the app inside is signed by the same
/// developer as this one. Until the very last step the installed app is left as it is.
struct Updater: Sendable {
    /// The app to replace.
    var app: URL
    /// What the new app's signature has to satisfy.
    var requirement: String
    var current: String

    enum Problem: Error { case download, checksum, image, signature, version, install, putOff }

    /// For the app that is running. Nil where it can't replace itself, so the user downloads
    /// the update: a build without a developer's signature, an app opened from its disk image
    /// or from a read-only copy macOS made of it, or a folder this user can't change.
    static func own() -> Updater? {
        let app = Bundle.main.bundleURL
        guard app.pathExtension == "app", !app.path.contains("/AppTranslocation/"), let id = Bundle.main.bundleIdentifier, let team = team(),
              FileManager.default.isWritableFile(atPath: app.path),
              FileManager.default.isWritableFile(atPath: app.deletingLastPathComponent().path) else { return nil }
        return Updater(app: app, requirement: "anchor apple generic and identifier \"\(id)\" and certificate leaf[subject.OU] = \"\(team)\"", current: appVersion)
    }

    /// Whether to install `version` without being asked, if that is switched on: only once nobody
    /// has used the Mac for five minutes, and each version only once. `offline` is how long ago
    /// a download last broke off; the next try is an hour later.
    static func mayStartAlone(_ version: String, tried: String?, offline: TimeInterval?, unused: TimeInterval) -> Bool {
        unused >= 300 && tried != version && (offline ?? .infinity) >= 3600
    }

    private static func team() -> String? {
        var code: SecCode?, file: SecStaticCode?, info: CFDictionary?
        guard SecCodeCopySelf([], &code) == errSecSuccess, let code, SecCodeCopyStaticCode(code, [], &file) == errSecSuccess, let file,
              SecCodeCopySigningInformation(file, SecCSFlags(rawValue: kSecCSSigningInformation), &info) == errSecSuccess else { return nil }
        let team = (info as? [String: Any])?[kSecCodeInfoTeamIdentifier as String] as? String
        return team.flatMap { $0.allSatisfy { $0.isASCII && ($0.isLetter || $0.isNumber) } ? $0 : nil }
    }

    /// Downloads and checks `release` and puts it in the app's place. The running app goes on
    /// from memory until it is restarted. `ready` is called before that, and can wait for a good moment, or say
    /// that this isn't one.
    func install(_ release: Release, session: URLSession = .shared, ready: @Sendable () async -> Bool = { true }) async throws {
        guard let list = try? await fetch(release.sums, session) else { throw Problem.download }
        // Files are added to a release one after another, the list last.
        guard let want = Self.checksum(of: release.dmg.lastPathComponent, in: list) else { throw Problem.download }
        guard let (file, answer) = try? await session.download(from: release.dmg), Self.isFine(answer) else { throw Problem.download }
        defer { try? FileManager.default.removeItem(at: file) }
        guard try Self.sha256(of: file) == want else { throw Problem.checksum }
        guard await ready() else { throw Problem.putOff }
        try await Task.detached(priority: .userInitiated) { try put(file) }.value
    }

    private func fetch(_ url: URL, _ session: URLSession) async throws -> String {
        let (d, answer) = try await session.data(from: url)
        guard Self.isFine(answer) else { throw Problem.download }
        return String(decoding: d, as: UTF8.self)
    }

    /// Files, in tests, have no status.
    private static func isFine(_ r: URLResponse) -> Bool { (r as? HTTPURLResponse).map { $0.statusCode == 200 } ?? true }

    /// `name`'s SHA-256 in a SHA256SUMS file.
    static func checksum(of name: String, in list: String) -> String? {
        for line in list.split(whereSeparator: \.isNewline) {
            let parts = line.split(separator: " ", maxSplits: 1, omittingEmptySubsequences: true)
            guard parts.count == 2, parts[0].count == 64 else { continue }
            if parts[1].trimmingCharacters(in: CharacterSet(charactersIn: " *")) == name { return parts[0].lowercased() }
        }
        return nil
    }

    private static func sha256(of file: URL) throws -> String {
        let h = try FileHandle(forReadingFrom: file)
        defer { try? h.close() }
        var sha = SHA256()
        while let part = try h.read(upToCount: 1 << 20), !part.isEmpty { sha.update(data: part) }
        return Data(sha.finalize()).hex
    }

    /// Takes the app out of the disk image and swaps it in.
    private func put(_ dmg: URL) throws {
        let fm = FileManager.default
        // On the app's own disk, so the swap at the end is a rename.
        guard let work = try? fm.url(for: .itemReplacementDirectory, in: .userDomainMask, appropriateFor: app, create: true) else { throw Problem.install }
        defer { try? fm.removeItem(at: work) }
        let mount = work.appendingPathComponent("image")
        // hdiutil goes by the ending for some kinds of image, and a download has another one.
        let image = work.appendingPathComponent("update.dmg")
        do { try fm.moveItem(at: dmg, to: image) } catch { throw Problem.install }
        guard Self.run("/usr/bin/hdiutil", ["attach", image.path, "-nobrowse", "-readonly", "-noautoopen", "-mountpoint", mount.path]) else { throw Problem.image }
        let new = work.appendingPathComponent(app.lastPathComponent)
        let copied = Self.run("/usr/bin/ditto", [mount.appendingPathComponent("TailClip.app").path, new.path])
        if !Self.run("/usr/bin/hdiutil", ["detach", mount.path]) { _ = Self.run("/usr/bin/hdiutil", ["detach", mount.path, "-force"]) }
        guard copied else { throw Problem.image }

        // The copy is what gets installed, so the copy is what is checked.
        try check(new)
        do { _ = try fm.replaceItemAt(app, withItemAt: new) } catch { throw Problem.install }
    }

    private func check(_ new: URL) throws {
        var code: SecStaticCode?, rule: SecRequirement?
        let how = SecCSFlags(rawValue: kSecCSCheckAllArchitectures | kSecCSStrictValidate | kSecCSCheckNestedCode)
        guard SecStaticCodeCreateWithPath(new as CFURL, [], &code) == errSecSuccess, let code,
              SecRequirementCreateWithString(requirement as CFString, [], &rule) == errSecSuccess, let rule,
              SecStaticCodeCheckValidity(code, how, rule) == errSecSuccess else { throw Problem.signature }
        // An older app would be signed just as well.
        let info = NSDictionary(contentsOf: new.appendingPathComponent("Contents/Info.plist"))
        guard let v = info?["CFBundleShortVersionString"] as? String, v.compare(current, options: .numeric) == .orderedDescending else { throw Problem.version }
    }

    private static func run(_ tool: String, _ args: [String]) -> Bool {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: tool)
        p.arguments = args
        p.standardInput = FileHandle.nullDevice
        p.standardOutput = FileHandle.nullDevice
        p.standardError = FileHandle.nullDevice
        do { try p.run() } catch { return false }
        p.waitUntilExit()
        return p.terminationStatus == 0
    }

    /// Opens the app again once this process has ended, and ends it. Returns only if that failed.
    @MainActor func restart() { _ = Self.restart(as: app) }

    /// Ends this process and opens `app` in its place. False if that failed.
    @MainActor static func restart(as app: URL) -> Bool {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/bin/sh")
        p.arguments = ["-c", "while kill -0 \"$1\" 2>/dev/null; do sleep 0.1; done; exec /usr/bin/open \"$2\"", "sh", String(getpid()), app.path]
        guard (try? p.run()) != nil else { return false }
        NSApp.terminate(nil)
        return true
    }
}
