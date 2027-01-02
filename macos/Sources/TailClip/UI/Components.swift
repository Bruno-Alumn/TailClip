import AppKit
import CoreImage.CIFilterBuiltins
import ImageIO
import SwiftUI

/// The menu bar glyph: a template image, so macOS tints it for light, dark and tinted menu bars.
let menuBarIcon: NSImage = {
    let img = Bundle.main.image(forResource: "MenuIconTemplate") ?? NSImage(systemSymbolName: "paperclip", accessibilityDescription: "TailClip")!
    img.isTemplate = true
    img.size = NSSize(width: 18, height: 18)
    // What VoiceOver calls the menu bar item.
    img.accessibilityDescription = "TailClip"
    return img
}()

/// The app's icon, from its own file. macOS would ask its icon service, and TailClip would hang
/// at its first start on a Mac where that doesn't answer, as the tests did, which have no such file.
let appIcon: NSImage = Bundle.main.image(forResource: "AppIcon") ?? NSImage(systemSymbolName: "paperclip", accessibilityDescription: nil) ?? NSImage()

func qrImage(_ text: String, size: CGFloat) -> NSImage? {
    let f = CIFilter.qrCodeGenerator()
    f.message = Data(text.utf8)
    f.correctionLevel = "M"
    guard let out = f.outputImage else { return nil }
    let scale = (size / out.extent.width).rounded(.down)
    let scaled = out.transformed(by: CGAffineTransform(scaleX: scale, y: scale))
    let rep = NSCIImageRep(ciImage: scaled)
    let img = NSImage(size: rep.size)
    img.addRepresentation(rep)
    return img
}

func platformSymbol(_ p: String) -> String {
    switch p {
    case "macos": return "laptopcomputer"
    case "windows": return "pc"
    case "linux": return "desktopcomputer"
    case "android": return "smartphone"
    default: return "display"
    }
}

func platformLabel(_ p: String) -> String {
    switch p {
    case "macos": return "Mac"
    case "windows": return "Windows"
    case "linux": return "Linux"
    case "android": return "Android"
    default: return "Device"
    }
}

func relativeTime(_ d: Date) -> String {
    let s = Date().timeIntervalSince(d)
    if s < 45 { return "just now" }
    let f = RelativeDateTimeFormatter()
    f.unitsStyle = .short
    return f.localizedString(for: d, relativeTo: Date())
}

func fileSize(_ n: UInt64) -> String {
    // Another device states the size, and can state more than the formatter counts to.
    ByteCountFormatter.string(fromByteCount: Int64(clamping: n), countStyle: .file)
}

/// A small status dot with a label, used in the menu header and device lists.
struct StatusDot: View {
    var color: Color
    var body: some View {
        Circle().fill(color).frame(width: 7, height: 7)
    }
}

extension Color {
    /// Behind white text. The accent color itself is too light for that.
    static let selection = Color(nsColor: .selectedContentBackgroundColor)
}

/// Something that is wrong, in a form. The color is only on the symbol: as text it would be too pale to read.
struct Warning: View {
    var text: String
    var tint: Color
    init(_ text: String, tint: Color = .orange) { (self.text, self.tint) = (text, tint) }

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 5) {
            Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(tint).accessibilityHidden(true)
            Text(text).fixedSize(horizontal: false, vertical: true)
        }
        .font(.callout)
    }
}

/// VoiceOver doesn't notice by itself that a message has appeared.
@MainActor func announce(_ message: String?) {
    if let message { AccessibilityNotification.Announcement(message).post() }
}

/// As tall as what is in it, up to a limit. A form that is given less scrolls.
struct UpTo: Layout {
    var height: CGFloat

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let size = subviews[0].sizeThatFits(ProposedViewSize(width: proposal.width, height: nil))
        return CGSize(width: size.width, height: min(size.height, height))
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        subviews[0].place(at: bounds.origin, proposal: ProposedViewSize(bounds.size))
    }
}

/// A rounded notice with an action, for things that need the user (permissions, updates).
struct Notice: View {
    var symbol: String
    var title: String
    var message: String
    /// Nil if there is nothing to click.
    var action: String?
    var tint: Color = .accentColor
    var perform: () -> Void

    var body: some View {
        HStack(alignment: .top, spacing: 10) {
            Image(systemName: symbol).font(.system(size: 15, weight: .medium)).foregroundStyle(tint).frame(width: 20).accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 3) {
                Text(title).font(.system(size: 12.5, weight: .semibold))
                Text(message).font(.system(size: 11.5)).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                if let action { Button(action, action: perform).buttonStyle(.link).font(.system(size: 11.5, weight: .medium)).padding(.top, 2) }
            }
            Spacer(minLength: 0)
        }
        .padding(10)
        .background(RoundedRectangle(cornerRadius: 9, style: .continuous).fill(tint.opacity(0.08)))
    }
}

/// What keeps the other devices from reaching this Mac, and what to do about it.
struct ConnectionNotice: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        if model.portTaken {
            Notice(symbol: "exclamationmark.triangle", title: "This Mac can’t receive clips",
                   message: "Another app uses port \(String(peerPort)), or TailClip is open for another user of this Mac.", action: "Try Again", tint: .red) {
                model.node?.askEveryone()
            }
        } else if !model.tailscaleInstalled {
            Notice(symbol: "network.slash", title: "Tailscale isn’t installed",
                   message: "TailClip finds your other devices through Tailscale.", action: "Get Tailscale", tint: .red) {
                NSWorkspace.shared.open(URL(string: "https://tailscale.com/download/mac")!)
            }
        } else if model.tailscaleOff {
            Notice(symbol: "network.slash", title: "Tailscale is off",
                   message: "Turn it on and TailClip reconnects by itself.", action: Tailnet.app == nil ? nil : "Open Tailscale", tint: .red) {
                if let app = Tailnet.app { NSWorkspace.shared.open(app) }
            }
        }
    }
}

/// A small picture of an image file. Decoding a large screenshot takes a moment, so that
/// happens off the main thread, and once per file.
struct Thumbnail: View {
    var file: URL
    @State private var image: NSImage?
    @MainActor private static var last: (file: URL, image: NSImage)?

    var body: some View {
        Color.primary.opacity(0.06)
            .overlay {
                if let image = image ?? (Self.last?.file == file ? Self.last?.image : nil) {
                    Image(nsImage: image).resizable().aspectRatio(contentMode: .fill)
                }
            }
            .task(id: file) {
                guard Self.last?.file != file else { image = Self.last?.image; return }
                image = nil
                let small = await Task.detached { [file] in Self.make(file) }.value
                guard !Task.isCancelled, let small else { return }
                let made = NSImage(cgImage: small, size: .zero)
                image = made
                Self.last = (file, made)
            }
    }

    /// 44 points on a Retina display, with room for wide images that are cropped to fill it.
    nonisolated static func make(_ file: URL, _ pixels: Int = 264) -> CGImage? {
        autoreleasepool {
            guard let source = CGImageSourceCreateWithURL(file as CFURL, [kCGImageSourceShouldCache: false] as CFDictionary) else { return nil }
            if let props = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any],
               let w = props[kCGImagePropertyPixelWidth] as? Int,
               let h = props[kCGImagePropertyPixelHeight] as? Int,
               w <= 0 || h <= 0 || Int64(w) * Int64(h) > 128_000_000 {
                return nil
            }
            let options: [CFString: Any] = [
                kCGImageSourceCreateThumbnailFromImageAlways: true,
                kCGImageSourceCreateThumbnailWithTransform: true,
                kCGImageSourceThumbnailMaxPixelSize: pixels,
                kCGImageSourceShouldCache: false,
                kCGImageSourceShouldCacheImmediately: true,
            ]
            return CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary)
        }
    }
}

/// Makes the small pictures of the list one after another: each screenshot takes tens of megabytes
/// while it is read, and a list can have 50.
actor SmallPictures {
    /// Nil if its file is no longer what was copied, or is no picture that macOS can read.
    func make(of sha: String, _ file: URL, _ node: Node) -> CGImage? {
        guard !Task.isCancelled else { return nil }
        let same: URL?
        if let held = node.heldFile(sha) {
            same = held
        } else if node.heldPath(sha) == file.path {
            // `heldFile` just read `file` and found it didn't match.
            return nil
        } else {
            same = Node.Contents(file)?.sha == sha ? file : nil
        }
        guard !Task.isCancelled, let same else { return nil }
        return Thumbnail.make(same, 112)
    }
}
