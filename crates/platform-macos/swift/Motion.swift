// How deskmage's own windows move, and what they are made of.
//
// * Movement is Core Animation's: springs that the window server's render
//   process draws, at the display's full rate. They stay smooth while
//   deskmage is busy, and cost it nothing per frame.
// * Springs are additive: each runs from where the last one was headed to
//   the new place, on top of those still under way. So one that is
//   interrupted keeps its speed and never jumps.
// * If the user asked macOS for less motion, things fade and do not move.

import AppKit
import QuartzCore

@MainActor enum Motion {
    struct Spring {
        let duration: Double
        let bounce: Double
    }

    /// One shape becomes another.
    static let morph = Spring(duration: 0.42, bounce: 0.14)
    /// Something comes.
    static let enter = Spring(duration: 0.32, bounce: 0.18)
    /// Something goes, or answers a press.
    static let quick = Spring(duration: 0.22, bounce: 0)
    /// How long a fade takes.
    static let fade = 0.16

    static var reduced: Bool { NSWorkspace.shared.accessibilityDisplayShouldReduceMotion }

    /// `layer` has been put at `new` and was at `old`: let it get there.
    static func glide(_ layer: CALayer, from old: CGRect, to new: CGRect, _ s: Spring) {
        guard !reduced else { return }
        let by = CGPoint(
            x: old.minX - new.minX + layer.anchorPoint.x * (old.width - new.width),
            y: old.minY - new.minY + layer.anchorPoint.y * (old.height - new.height))
        if by != .zero {
            add(layer, "position", from: NSValue(point: by), to: NSValue(point: .zero), s)
        }
        let more = CGSize(width: old.width - new.width, height: old.height - new.height)
        if more != .zero {
            add(layer, "bounds.size", from: NSValue(size: more), to: NSValue(size: .zero), s)
        }
    }

    private static func add(_ layer: CALayer, _ path: String, from: Any, to: Any, _ s: Spring) {
        let a = spring(path, s)
        a.fromValue = from
        a.toValue = to
        a.isAdditive = true
        // No key: it adds to those that still run.
        layer.add(a, forKey: nil)
    }

    private static func spring(_ path: String, _ s: Spring) -> CASpringAnimation {
        let a = CASpringAnimation(perceptualDuration: s.duration, bounce: s.bounce)
        a.keyPath = path
        a.duration = a.settlingDuration
        a.preferredFrameRateRange = CAFrameRateRange(minimum: 60, maximum: 120, preferred: 120)
        return a
    }

    /// Grow or shrink a view's `layer` around its middle, from the size it
    /// shows now (or `start`) to `scale`.
    static func scale(_ layer: CALayer, from start: CGFloat? = nil, to scale: CGFloat, _ s: Spring) {
        let new = around(layer, scale)
        let old = start.map { around(layer, $0) } ?? layer.presentation()?.transform ?? layer.transform
        still { layer.transform = new }
        guard !reduced else { return }
        let a = spring("transform", s)
        a.fromValue = NSValue(caTransform3D: old)
        a.toValue = NSValue(caTransform3D: new)
        layer.add(a, forKey: "scale")
    }

    /// `layer` comes, from `start` times its size, around its anchor.
    static func pop(_ layer: CALayer, from start: CGFloat) {
        fade(layer, from: 0, to: 1)
        guard !reduced else { return }
        let a = spring("transform.scale", enter)
        a.fromValue = start
        a.toValue = 1
        layer.add(a, forKey: "pop")
    }

    /// `layer` fades and is taken out of what it is in.
    static func drop(_ layer: CALayer) {
        fade(layer, to: 0)
        DispatchQueue.main.asyncAfter(deadline: .now() + fade + 0.03) {
            MainActor.assumeIsolated { layer.removeFromSuperlayer() }
        }
    }

    /// A view's own layer turns around its corner, not its middle.
    private static func around(_ layer: CALayer, _ s: CGFloat) -> CATransform3D {
        let x = (0.5 - layer.anchorPoint.x) * layer.bounds.width
        let y = (0.5 - layer.anchorPoint.y) * layer.bounds.height
        let there = CATransform3DMakeTranslation(x, y, 0)
        return CATransform3DTranslate(CATransform3DScale(there, s, s, 1), -x, -y, 0)
    }

    static func fade(_ layer: CALayer, from start: Float? = nil, to opacity: Float, _ time: Double = fade) {
        let old = start ?? layer.presentation()?.opacity ?? layer.opacity
        still { layer.opacity = opacity }
        let a = CABasicAnimation(keyPath: "opacity")
        a.fromValue = old
        a.toValue = opacity
        a.duration = time
        a.timingFunction = CAMediaTimingFunction(name: .easeOut)
        layer.add(a, forKey: "fade")
    }

    /// The old words `out` go up and fade, then the new ones `in` come from
    /// below.
    static func roll(out: CALayer, in new: CALayer) {
        let now = CACurrentMediaTime(), way: CGFloat = reduced ? 0 : 7
        still {
            out.opacity = 0
            new.opacity = 1
        }
        for (l, from, to, dy0, dy1, begin, time, timing) in [
            (out, out.presentation()?.opacity ?? 1, Float(0), CGFloat(0), -way, 0.0, 0.1, CAMediaTimingFunctionName.easeIn),
            (new, Float(0), Float(1), way, CGFloat(0), 0.07, 0.2, .easeOut),
        ] {
            let fade = CABasicAnimation(keyPath: "opacity")
            fade.fromValue = from
            fade.toValue = to
            let move = CABasicAnimation(keyPath: "transform.translation.y")
            move.fromValue = dy0
            move.toValue = dy1
            let both = CAAnimationGroup()
            both.animations = [fade, move]
            both.beginTime = l.convertTime(now, from: nil) + begin
            both.duration = time
            both.fillMode = .backwards
            both.timingFunction = CAMediaTimingFunction(name: timing)
            l.removeAnimation(forKey: "roll")
            l.add(both, forKey: "roll")
        }
    }

    /// The corners of `layer` follow it from a radius of `start` to theirs.
    static func round(_ layer: CALayer, from start: CGFloat, _ s: Spring) {
        guard !reduced else { return }
        let a = spring("cornerRadius", s)
        a.fromValue = start
        a.toValue = layer.cornerRadius
        layer.add(a, forKey: "round")
    }


    /// A light that breathes: there is work under way. It needs few frames.
    static func breathe(_ layer: CALayer, _ on: Bool) {
        guard on, !reduced else { return layer.removeAnimation(forKey: "breath") }
        guard layer.animation(forKey: "breath") == nil else { return }
        let a = CABasicAnimation(keyPath: "opacity")
        a.fromValue = 1
        a.toValue = 0.35
        a.duration = 0.9
        a.autoreverses = true
        a.repeatCount = .infinity
        a.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
        a.preferredFrameRateRange = CAFrameRateRange(minimum: 15, maximum: 30, preferred: 30)
        layer.add(a, forKey: "breath")
    }

    /// Fade a whole window, its shadow and material included. `then` runs
    /// at the end.
    static func fade(_ window: NSWindow, to alpha: CGFloat, then: (@MainActor @Sendable () -> Void)? = nil) {
        NSAnimationContext.runAnimationGroup { c in
            c.duration = fade
            c.timingFunction = CAMediaTimingFunction(name: .easeOut)
            window.animator().alphaValue = alpha
        } completionHandler: {
            MainActor.assumeIsolated { then?() }
        }
    }

    /// Change layers at once, without Core Animation's own animations.
    static func still(_ change: () -> Void) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        change()
        CATransaction.commit()
    }
}

/// y grows downward, and nothing in it takes a click.
///
/// `nonisolated`, as all of deskmage's views that only answer yes: if a
/// program reads its own windows through accessibility, AppKit asks them on
/// the thread that reads, and Swift ends the program where it finds an
/// answer that belongs to the main one.
class StageView: NSView {
    nonisolated override var isFlipped: Bool { true }
}

// MARK: - Material

/// What the command bar and the review card are made of: Liquid Glass from
/// macOS 26 on, and the material of the system's own panels before that. It
/// follows the system's look, light or dark. If the user asked for less
/// transparency, macOS makes both opaque.
@MainActor enum Material {
    /// A view of `size` that shows `content` on the material.
    static func panel(_ size: NSSize, radius: CGFloat, content: NSView) -> NSView {
        content.frame = NSRect(origin: .zero, size: size)
        content.autoresizingMask = [.width, .height]
        if #available(macOS 26.0, *) {
            let glass = NSGlassEffectView(frame: content.frame)
            glass.cornerRadius = radius
            glass.contentView = content
            return glass
        }
        let fx = NSVisualEffectView(frame: content.frame)
        fx.material = .popover
        fx.blendingMode = .behindWindow
        fx.state = .active
        fx.maskImage = mask(radius)
        fx.addSubview(content)
        return fx
    }

    /// `face` (of `size`) with a shadow around it, in a view that is `margin`
    /// larger on every side. macOS gives a window whose glass holds a field
    /// with the keyboard an angular shadow; and this one grows with the face.
    static func raised(_ face: NSView, _ size: NSSize, radius: CGFloat, margin: CGFloat) -> NSView {
        let all = NSRect(x: 0, y: 0, width: size.width + 2 * margin, height: size.height + 2 * margin)
        let host = NSView(frame: all)
        host.wantsLayer = true
        let hole = all.insetBy(dx: margin, dy: margin)
        let edge = CGPath(roundedRect: hole, cornerWidth: radius, cornerHeight: radius, transform: nil)
        let dark = CAShapeLayer()
        dark.frame = all
        dark.path = edge
        dark.fillColor = nil
        dark.strokeColor = NSColor(white: 0, alpha: 0.22).cgColor
        dark.lineWidth = 1
        dark.shadowPath = edge
        dark.shadowOpacity = 0.3
        dark.shadowRadius = 13
        dark.shadowOffset = CGSize(width: 0, height: -7)
        // Only around the face: what is under the glass shines through it.
        let around = CGMutablePath()
        around.addRect(all)
        around.addPath(edge)
        let mask = CAShapeLayer()
        mask.frame = all
        mask.path = around
        mask.fillRule = .evenOdd
        dark.mask = mask
        host.layer?.addSublayer(dark)
        face.frame = hole
        host.addSubview(face)
        return host
    }

    /// A stretchable shape with Apple's continuous corners. A mask, unlike a
    /// layer's own corners, shapes the window's shadow too.
    private static func mask(_ r: CGFloat) -> NSImage {
        // Continuous corners reach further than their radius.
        let edge = ceil(r * 1.6)
        let side = edge * 2 + 1
        let image = NSImage(size: NSSize(width: side, height: side), flipped: false) { box in
            NSColor.black.setFill()
            NSBezierPath(roundedRect: box, xRadius: r, yRadius: r).fill()
            return true
        }
        image.capInsets = NSEdgeInsets(top: edge, left: edge, bottom: edge, right: edge)
        image.resizingMode = .stretch
        return image
    }
}
