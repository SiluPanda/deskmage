// Deskmage's mark, small: a pointer in the middle of an open pointer, like
// the logo's labyrinth with only its last wall and its way in.

import AppKit

enum Mark {
    /// A template: it takes the color of its place, the menu bar or a view's
    /// tint. Its lines are made for 18 points and are sharp at every size.
    static func image(_ side: CGFloat, _ name: String? = nil) -> NSImage {
        let image = NSImage(size: NSSize(width: side, height: side), flipped: true) { _ in
            let s = side / 18
            NSColor.black.set()
            let middle = line([(5.27, 6.4), (9.12, 10.25), (6.62, 10.25), (5.27, 11.6)], s, width: 0.5)
            middle.close()
            middle.fill()
            middle.stroke()
            line([(10.05, 12.15), (7.41, 12.15), (3.37, 16.19), (3.37, 1.81), (12.99, 11.43)], s, width: 1.3).stroke()
            return true
        }
        image.isTemplate = true
        image.accessibilityDescription = name
        return image
    }

    private static func line(_ points: [(CGFloat, CGFloat)], _ s: CGFloat, width: CGFloat) -> NSBezierPath {
        let path = NSBezierPath()
        path.lineWidth = width * s
        path.lineJoinStyle = .round
        path.lineCapStyle = .round
        for (i, p) in points.enumerated() {
            let to = NSPoint(x: p.0 * s, y: p.1 * s)
            if i == 0 { path.move(to: to) } else { path.line(to: to) }
        }
        return path
    }
}
