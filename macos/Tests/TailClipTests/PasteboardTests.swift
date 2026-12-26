import AppKit
import XCTest
@testable import TailClip

/// The clipboard watcher on a pasteboard of its own, so nothing touches the real one.
@MainActor
final class PasteboardTests: XCTestCase {
    private var pb: NSPasteboard!
    private var watcher: PasteboardWatcher!
    private var copied: [PasteboardWatcher.Copied] = []

    override func setUp() async throws {
        pb = NSPasteboard.withUniqueName()
        copied = []
    }

    override func tearDown() async throws {
        watcher?.stop()
        pb.releaseGlobally()
    }

    private func watch(idle: TimeInterval = 0) {
        watcher = PasteboardWatcher(pb, idle: { idle }, mayCopy: { false })
        watcher.onCopy = { [unowned self] in copied.append($0) }
        watcher.start()
    }

    private func until(_ timeout: TimeInterval = 3, _ done: () -> Bool) async {
        let end = Date().addingTimeInterval(timeout)
        while !done(), Date() < end { try? await Task.sleep(for: .milliseconds(5)) }
    }

    private var texts: [String] { copied.compactMap { if case .text(let s, _) = $0 { s } else { nil } } }

    func testACopyIsNoticedOnceAndQuickly() async {
        watch()
        var took: [TimeInterval] = []
        for i in 0..<5 {
            let started = Date()
            pb.clearContents()
            pb.setString("copy \(i)", forType: .string)
            await until { texts.count > i }
            took.append(Date().timeIntervalSince(started))
        }
        // The middle one: a computer that is busy with something else can hold up any of them.
        // With the pace for a Mac that nobody uses, all of them would take a second.
        XCTAssertLessThan(took.sorted()[2], 0.75)
        try? await Task.sleep(for: .milliseconds(400))
        XCTAssertEqual(texts, (0..<5).map { "copy \($0)" })
    }

    func testWhatIsAboutToBeReadIsSaidUnlessItStaysHere() async {
        let front = PasteboardWatcher.Source(id: "a.b", name: "AB")
        var said: [PasteboardWatcher.Source?] = [], texts: [Bool] = []
        watcher = PasteboardWatcher(pb, idle: { 0 }, inFront: { front })
        watcher.onCopy = { [unowned self] in copied.append($0) }
        watcher.willRead = { [unowned self] in XCTAssertTrue(copied.isEmpty); said.append($0); texts.append($1) }
        watcher.start()
        func copy(_ type: String?, _ value: String = "") async {
            copied = []
            pb.clearContents()
            pb.setString("text", forType: .string)
            if let type { pb.setString(value, forType: .init(type)) }
            XCTAssertTrue(watcher.isBehind())
            await until(0.3) { !watcher.isBehind() }
        }
        await copy(nil)
        XCTAssertEqual(said, [front])
        XCTAssertEqual(self.texts, ["text"])
        await copy("com.apple.is-remote-clipboard")
        XCTAssertEqual(said, [front, nil], "from another device, whatever is in front here")
        for type in PasteboardWatcher.privateTypes { await copy(type) }
        await copy("org.nspasteboard.source", "c.d")
        XCTAssertEqual(texts, [true, true])
        for type in ["public.png", "public.tiff", "public.jpeg"] { await copy(type) }
        await copy("public.file-url", "file:///tmp/a")
        await copy("public.html", "<b>text</b>")
        XCTAssertEqual(texts.dropFirst(2), [false, false, false, false, true])
        watcher.write(text: "from another device")
        watcher.paused = true
        pb.clearContents()
        pb.setString("while paused", forType: .string)
        XCTAssertFalse(watcher.isBehind())
        XCTAssertEqual(said.count, 7)
    }

    func testACopyIsNoticedWhileNobodyTouchesTheMac() async {
        watch(idle: 3600)
        pb.clearContents()
        pb.setString("from a script", forType: .string)
        await until { !texts.isEmpty }
        XCTAssertEqual(texts, ["from a script"])
    }

    func testItLooksMostOftenWhenSomethingMayBeCopied() {
        var idle: TimeInterval = 0, held = false
        watcher = PasteboardWatcher(pb, idle: { idle }, mayCopy: { held })
        let now = Date()
        XCTAssertEqual(watcher.pause(at: now), PasteboardWatcher.busy)
        held = true
        XCTAssertEqual(watcher.pause(at: now), PasteboardWatcher.copying)
        // ⌘ is let go before a slow app has copied.
        held = false
        XCTAssertEqual(watcher.pause(at: now + 0.4), PasteboardWatcher.copying)
        XCTAssertEqual(watcher.pause(at: now + 0.6), PasteboardWatcher.busy)
        // Not for ever, if a key is stuck.
        (idle, held) = (60, true)
        XCTAssertEqual(watcher.pause(at: now + 60), PasteboardWatcher.quiet)
        idle = 3600
        XCTAssertEqual(watcher.pause(at: now + 3600), PasteboardWatcher.quiet)
    }

    func testTheMacsOwnIdleClockWorks() async {
        // The clock the app runs with (seconds since the last key or click), not a stand-in.
        watcher = PasteboardWatcher(pb)
        watcher.onCopy = { [unowned self] in copied.append($0) }
        watcher.start()
        pb.clearContents()
        pb.setString("with the real clock", forType: .string)
        await until { !texts.isEmpty }
        XCTAssertEqual(texts, ["with the real clock"])
    }

    func testACopyThatTakesItsTimeIsWaitedFor() async {
        watch()
        pb.clearContents()
        try? await Task.sleep(for: .milliseconds(500))
        XCTAssertTrue(copied.isEmpty)
        pb.setString("at last", forType: .string)
        await until { !texts.isEmpty }
        XCTAssertEqual(texts, ["at last"])
    }

    func testOnlyTheLastOfSeveralQuickCopiesCounts() async {
        watch()
        for i in 0..<10 {
            pb.clearContents()
            pb.setString("step \(i)", forType: .string)
        }
        await until { !texts.isEmpty }
        try? await Task.sleep(for: .milliseconds(400))
        XCTAssertEqual(texts, ["step 9"])
    }

    func testNothingIsReadWhilePausedOrSentAfterwards() async {
        watch()
        watcher.paused = true
        pb.clearContents()
        pb.setString("while paused", forType: .string)
        try? await Task.sleep(for: .milliseconds(400))
        watcher.paused = false
        try? await Task.sleep(for: .milliseconds(400))
        XCTAssertTrue(copied.isEmpty)
        pb.clearContents()
        pb.setString("after", forType: .string)
        await until { !texts.isEmpty }
        XCTAssertEqual(texts, ["after"])
    }

    func testPasswordsAndOwnWritesAreLeftAlone() async {
        watch()
        for type in PasteboardWatcher.privateTypes.sorted() {
            pb.clearContents()
            pb.setString("secret", forType: .string)
            pb.setString("", forType: .init(type))
            try? await Task.sleep(for: .milliseconds(400))
        }
        watcher.write(text: "tailclip://join?k=…", secret: true)
        XCTAssertTrue(pb.types?.contains(.init("org.nspasteboard.ConcealedType")) == true)
        XCTAssertEqual(pb.string(forType: .string), "tailclip://join?k=…")
        watcher.write(text: "from another device")
        try? await Task.sleep(for: .milliseconds(400))
        XCTAssertTrue(copied.isEmpty)
    }

    // MARK: text or picture

    /// What a copy comes out as, given the types an app puts on the clipboard.
    private func copy(_ types: [(NSPasteboard.PasteboardType, String?)]) async -> String {
        let had = copied.count
        pb.clearContents()
        let item = NSPasteboardItem()
        for (type, text) in types {
            if let text { item.setString(text, forType: type) } else { item.setData(Self.picture(type), forType: type) }
        }
        pb.writeObjects([item])
        await until { copied.count > had }
        guard copied.count > had else { return "nothing" }
        switch copied[had] {
        case .text(let s, _): return s
        case .image(let d, let isPNG): return NSBitmapImageRep(data: d) == nil ? "broken" : isPNG ? "png" : "picture"
        case .files(let f): return f[0].lastPathComponent
        }
    }

    private static func picture(_ type: NSPasteboard.PasteboardType) -> Data {
        let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 4, pixelsHigh: 4, bitsPerSample: 8, samplesPerPixel: 4,
                                   hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
        switch type {
        case .png: return rep.representation(using: .png, properties: [:])!
        case .tiff: return rep.tiffRepresentation!
        default: return rep.representation(using: .jpeg, properties: [:])!
        }
    }

    func testCopiesThatCarryTextAndAPicture() async {
        watch()
        let rtf = NSPasteboard.PasteboardType.rtf, html = NSPasteboard.PasteboardType.html
        let jpeg = NSPasteboard.PasteboardType("public.jpeg"), url = NSPasteboard.PasteboardType.URL, file = NSPasteboard.PasteboardType.fileURL
        let cases: [(String, [(NSPasteboard.PasteboardType, String?)], String)] = [
            ("Excel and Numbers cells", [(.string, "1\t2\n3\t4"), (.tabularText, "1\t2\n3\t4"), (html, "<table></table>"), (rtf, "{\\rtf1 1}"), (.pdf, "%PDF"), (.tiff, nil), (.png, nil)], "1\t2\n3\t4"),
            ("one cell", [(.string, "42"), (.tiff, nil)], "42"),
            ("a cell with a link", [(.string, "https://example.com"), (html, "<table><td><a href=\"https://example.com\">https://example.com</a></td></table>"), (.png, nil)], "https://example.com"),
            ("Firefox's Copy Image", [(.string, "https://example.com/b.png"), (html, "<IMG src=x>"), (.png, nil)], "png"),
            ("empty cells with their HTML", [(.string, "\t\n"), (html, "<table></table>"), (.png, nil)], "png"),
            ("a slide's text", [(.png, nil), (.string, "Agenda"), (rtf, "{\\rtf1 Agenda}")], "Agenda"),
            ("a slide", [(.pdf, "%PDF"), (.tiff, nil), (.png, nil)], "png"),
            ("empty cells", [(.string, "\t\t\n\t\t"), (.png, nil)], "png"),
            ("Safari's Copy Image", [(.tiff, nil), (url, "https://example.com/a%20b.png"), (.string, "https://example.com/a%20b.png")], "picture"),
            ("Chrome's Copy Image", [(.png, nil), (html, "<img src=x>"), (.init("org.chromium.source-url"), "https://example.com")], "png"),
            ("a picture in a document", [(.string, "\u{FFFC}"), (.tiff, nil)], "picture"),
            ("a screenshot", [(.png, nil)], "png"),
            ("a photo as JPEG", [(jpeg, nil)], "picture"),
            ("a file in Finder", [(file, "file:///usr/share/dict/words"), (.string, "words"), (.tiff, nil)], "words"),
            ("a link", [(.string, "https://example.com"), (url, "https://example.com")], "https://example.com"),
        ]
        for (name, types, expected) in cases {
            let got = await copy(types)
            XCTAssertEqual(got, expected, name)
        }
    }

    func testFormattingIsReadAsHTMLAndWrittenWithItsCharset() async throws {
        watch()
        func html(_ types: [(NSPasteboard.PasteboardType, String?)]) async -> String? {
            _ = await copy(types)
            if case .text(_, let rich)? = copied.last { return rich?.html }
            return nil
        }
        let browser = await html([(.string, "fett ü"), (.html, "<b>fett</b> ü"), (.rtf, "{\\rtf1 no}")])
        XCTAssertEqual(browser, "<b>fett</b> ü")
        // TextEdit, Xcode and others have no HTML.
        let edit = await html([(.string, "fett ü"), (.rtf, "{\\rtf1\\ansi {\\b fett} \\u252?}")])
        XCTAssertTrue(edit?.contains("<b>fett</b> ü") == true, edit ?? "none")
        let plain = await html([(.string, "plain")])
        XCTAssertNil(plain)
        let long = await html([(.string, String(repeating: "x", count: maxRichText + 1)), (.html, "<b>x</b>")])
        XCTAssertNil(long)

        watcher.write(text: "fett ü", html: "<b>fett</b> ü")
        XCTAssertEqual(pb.string(forType: .string), "fett ü")
        XCTAssertEqual(pb.string(forType: .html), "<meta charset=\"utf-8\"><b>fett</b> ü")
        // What Mac apps make of it when it is pasted.
        let pasted = try XCTUnwrap(pb.data(forType: .html).flatMap { NSAttributedString(html: $0, documentAttributes: nil) })
        XCTAssertEqual(pasted.string.trimmingCharacters(in: .newlines), "fett ü")
        XCTAssertTrue((pasted.attribute(.font, at: 0, effectiveRange: nil) as? NSFont)?.fontDescriptor.symbolicTraits.contains(.bold) == true)
        watcher.write(text: "x", html: "<meta charset='utf-8'>x")
        XCTAssertEqual(pb.string(forType: .html), "<meta charset='utf-8'>x")
        watcher.write(text: "plain")
        XCTAssertNil(pb.string(forType: .html))
    }

    func testTextThatIsMoreThanAnAddressWinsOverAPicture() {
        for s in ["42", "  Total ", "https://example.com is down", "https://a.example\nhttps://b.example", "/ 5", "and/or", "/approve the second draft", "1:30", "note: read this",
                  String(repeating: "a", count: 100_000)] {
            XCTAssertTrue(PasteboardWatcher.prefersText(s), String(s.prefix(40)))
        }
        for s in [nil, "", " \n\t", "\u{FFFC}", "\u{200B}\n", "https://example.com/pic.png?w=1#x", " https://example.com \n", "HTTP://EXAMPLE.COM", "www.example.com/a.png", "file:///tmp/a.png",
                  "data:image/png;base64,AAAA", "blob:https://example.com/1-2", "/Users/me/My Pictures/A cat.png", "~/a.png", "C:\\Users\\me\\My cat.png", "\\\\server\\share\\a.png"] {
            XCTAssertFalse(PasteboardWatcher.prefersText(s), s ?? "nil")
        }
    }

    /// Spreadsheets draw the picture only when somebody asks for it, which can take seconds.
    func testThePictureOfTextIsNeverAskedFor() async {
        final class Drawing: NSObject, NSPasteboardItemDataProvider {
            var asked: [String] = []
            func pasteboard(_ pasteboard: NSPasteboard?, item: NSPasteboardItem, provideDataForType type: NSPasteboard.PasteboardType) { asked.append(type.rawValue) }
        }
        watch()
        let drawing = Drawing(), item = NSPasteboardItem()
        item.setString("1\t2", forType: .string)
        item.setDataProvider(drawing, forTypes: [.tiff, .png])
        pb.clearContents()
        pb.writeObjects([item])
        await until { !texts.isEmpty }
        XCTAssertEqual(texts, ["1\t2"])
        XCTAssertEqual(drawing.asked, [])
    }

    func testAnUnreadCopyIsKnownAtOnce() async {
        watch(idle: 3600)
        XCTAssertFalse(watcher.isBehind())
        pb.clearContents()
        pb.setString("just now", forType: .string)
        XCTAssertTrue(watcher.isBehind())
        let asked = Date()
        await until { !watcher.isBehind() }
        XCTAssertEqual(texts, ["just now"])
        XCTAssertLessThan(Date().timeIntervalSince(asked), 0.5)
        // Emptied by a password manager: there is nothing to wait for in the end.
        pb.clearContents()
        XCTAssertTrue(watcher.isBehind())
        await until { !watcher.isBehind() }
        XCTAssertFalse(watcher.isBehind())
    }
}
