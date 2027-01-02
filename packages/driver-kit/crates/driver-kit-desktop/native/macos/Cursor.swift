// The drawn cursor that shows where this controller works. `Controller.swift`
// follows in the same file when a host builds it.
import AppKit

/// A picture in a small panel. Clicks go through to whatever is below it, and
/// it disappears with this process.
final class Cursor {
    final class Picture: NSView {
        /// Where the arrow points, from the top left. Leaves room for its outline.
        static let tip = CGPoint(x: 3, y: 3)
        static let arrow = [
            tip, CGPoint(x: 3, y: 23), CGPoint(x: 8, y: 18.5), CGPoint(x: 11.5, y: 26),
            CGPoint(x: 15, y: 24.5), CGPoint(x: 11.5, y: 17), CGPoint(x: 18, y: 17)]
        static let label = CGPoint(x: 18, y: 22)
        static let margin = CGSize(width: 7, height: 3)

        var color = NSColor.black
        var text = NSAttributedString()

        override var isFlipped: Bool { true }

        var badge: CGRect {
            guard text.length > 0 else { return CGRect(origin: Self.label, size: .zero) }
            let size = text.size()
            return CGRect(x: Self.label.x, y: Self.label.y, width: ceil(size.width) + 2 * Self.margin.width,
                          height: ceil(size.height) + 2 * Self.margin.height)
        }
        /// Everything drawn, arrow and label.
        var size: CGSize { CGSize(width: max(22, badge.maxX + 1), height: max(30, badge.maxY + 1)) }

        override func draw(_ dirty: NSRect) {
            let outline = NSBezierPath()
            outline.move(to: Self.arrow[0])
            for point in Self.arrow.dropFirst() { outline.line(to: point) }
            outline.close()
            outline.lineWidth = 2
            outline.lineJoinStyle = .round
            color.setFill()
            outline.fill()
            NSColor.white.setStroke()
            outline.stroke()
            guard text.length > 0 else { return }
            color.setFill()
            NSBezierPath(roundedRect: badge, xRadius: badge.height / 2, yRadius: badge.height / 2).fill()
            text.draw(at: CGPoint(x: badge.minX + Self.margin.width, y: badge.minY + Self.margin.height))
        }
    }

    let panel: NSPanel
    let picture = Picture()
    /// Show it in this controller's own captures.
    var captured = true

    init() {
        // A prohibited process may not create windows. This still adds no Dock item.
        NSApplication.shared.setActivationPolicy(.accessory)
        panel = NSPanel(contentRect: .zero, styleMask: [.borderless, .nonactivatingPanel], backing: .buffered,
                        defer: false)
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = false
        panel.ignoresMouseEvents = true
        panel.hidesOnDeactivate = false
        panel.animationBehavior = .none
        panel.collectionBehavior = [.canJoinAllSpaces, .stationary, .ignoresCycle, .fullScreenAuxiliary]
        panel.contentView = picture
    }

    var id: CGWindowID { CGWindowID(panel.windowNumber) }

    func dress(_ color: [Int], _ label: String, captured: Bool) {
        let parts = color.map { CGFloat($0) / 255 }
        picture.color = NSColor(srgbRed: parts[0], green: parts[1], blue: parts[2], alpha: 1)
        let bright = 0.299 * parts[0] + 0.587 * parts[1] + 0.114 * parts[2] > 0.6
        picture.text = NSAttributedString(string: label, attributes: [
            .font: NSFont.systemFont(ofSize: 11, weight: .semibold),
            .foregroundColor: bright ? NSColor.black : NSColor.white])
        self.captured = captured
        // Keep the arrow where it points while the label changes size.
        let corner = NSPoint(x: panel.frame.minX, y: panel.frame.maxY)
        panel.setContentSize(picture.size)
        panel.setFrameTopLeftPoint(corner)
        picture.needsDisplay = true
        panel.displayIfNeeded()
    }

    func move(to point: CGPoint) {
        // AppKit measures up from the bottom of the main display.
        let height = CGDisplayBounds(CGMainDisplayID()).height
        panel.setFrameTopLeftPoint(NSPoint(x: point.x - Picture.tip.x, y: height - point.y + Picture.tip.y))
        CATransaction.flush()
    }

    /// Show it right above one window, so windows that cover the target also cover the cursor.
    func rise(above window: CGWindowID) {
        let info = CGWindowListCopyWindowInfo([.optionIncludingWindow], window) as? [[String: Any]]
        guard window != 0, let layer = info?.first?[kCGWindowLayer as String] as? Int else {
            return panel.orderFrontRegardless()
        }
        panel.level = NSWindow.Level(rawValue: layer)
        panel.order(.above, relativeTo: Int(window))
    }

    func hide() { panel.orderOut(nil) }
}
