import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

// Draws the Remote Zen app icon and writes App/Assets.xcassets/AppIcon.appiconset.
// Run from apple/:  swift tools/make-icon.swift
//
// The mark: an open ensō (the zen circle) around a terminal prompt ">_",
// on a dusk gradient. iOS gets a full-bleed square (the system rounds it);
// the Mac gets the inset rounded square with a soft shadow that macOS expects.

let cs = CGColorSpace(name: CGColorSpace.sRGB)!

func draw(mac: Bool, size: Int) -> CGImage {
    let ctx = CGContext(data: nil, width: size, height: size, bitsPerComponent: 8, bytesPerRow: 0,
                        space: cs, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    let k = CGFloat(size) / 1024
    ctx.scaleBy(x: k, y: k)
    var rect = CGRect(x: 0, y: 0, width: 1024, height: 1024)
    if mac {
        rect = rect.insetBy(dx: 100, dy: 100).offsetBy(dx: 0, dy: 10)
        let shape = CGPath(roundedRect: rect, cornerWidth: 185, cornerHeight: 185, transform: nil)
        ctx.saveGState()
        ctx.setShadow(offset: CGSize(width: 0, height: -12), blur: 28, color: CGColor(gray: 0, alpha: 0.35))
        ctx.addPath(shape); ctx.setFillColor(CGColor(gray: 0, alpha: 1)); ctx.fillPath()
        ctx.restoreGState()
        ctx.addPath(shape); ctx.clip()
    }
    // Background: deep indigo at the top to dark teal at the bottom.
    let bg = CGGradient(colorsSpace: cs, colors: [CGColor(srgbRed: 0.13, green: 0.14, blue: 0.33, alpha: 1),
                                                  CGColor(srgbRed: 0.04, green: 0.36, blue: 0.40, alpha: 1)] as CFArray,
                        locations: [0, 1])!
    ctx.drawLinearGradient(bg, start: CGPoint(x: rect.minX, y: rect.maxY), end: CGPoint(x: rect.maxX, y: rect.minY), options: [])
    let glow = CGGradient(colorsSpace: cs, colors: [CGColor(gray: 1, alpha: 0.14), CGColor(gray: 1, alpha: 0)] as CFArray,
                          locations: [0, 1])!
    ctx.drawLinearGradient(glow, start: CGPoint(x: rect.midX, y: rect.maxY), end: CGPoint(x: rect.midX, y: rect.midY), options: [])

    let s = rect.width / 1024
    let c = CGPoint(x: rect.midX, y: rect.midY)
    ctx.setLineCap(.round); ctx.setLineJoin(.round)
    ctx.setShadow(offset: CGSize(width: 0, height: -8 * s), blur: 24 * s, color: CGColor(gray: 0, alpha: 0.25))

    // The ensō: a brush circle that thins towards its end, open at the upper right.
    let r = 330 * s
    let start = CGFloat.pi * 0.30, sweep = CGFloat.pi * 1.80
    let steps = 240
    // Half the brush width at t in 0...1: thick where the brush lands, thin where it lifts.
    func half(_ t: CGFloat) -> CGFloat { (13 + 23 * sin(.pi * min(1, t * 1.6)) * (1 - 0.55 * t)) * s }
    func point(_ t: CGFloat, _ radius: CGFloat) -> CGPoint {
        let a = start + sweep * t
        return CGPoint(x: c.x + radius * cos(a), y: c.y + radius * sin(a))
    }
    // One outline (outer edge, round end, inner edge back, round start), so the shadow falls once.
    let enso = CGMutablePath()
    enso.move(to: point(0, r + half(0)))
    for i in 1...steps { let t = CGFloat(i) / CGFloat(steps); enso.addLine(to: point(t, r + half(t))) }
    enso.addArc(center: point(1, r), radius: half(1), startAngle: start + sweep, endAngle: start + sweep + .pi, clockwise: false)
    for i in stride(from: steps, through: 0, by: -1) { let t = CGFloat(i) / CGFloat(steps); enso.addLine(to: point(t, r - half(t))) }
    enso.addArc(center: point(0, r), radius: half(0), startAngle: start + .pi, endAngle: start + 2 * .pi, clockwise: false)
    enso.closeSubpath()
    ctx.setFillColor(CGColor(srgbRed: 0.96, green: 0.93, blue: 0.86, alpha: 1))
    ctx.addPath(enso); ctx.fillPath()

    // The prompt ">_".
    ctx.setStrokeColor(CGColor(gray: 1, alpha: 1))
    ctx.setLineWidth(64 * s)
    ctx.move(to: CGPoint(x: c.x - 170 * s, y: c.y + 120 * s))
    ctx.addLine(to: CGPoint(x: c.x - 40 * s, y: c.y))
    ctx.addLine(to: CGPoint(x: c.x - 170 * s, y: c.y - 120 * s))
    ctx.strokePath()
    ctx.move(to: CGPoint(x: c.x + 40 * s, y: c.y - 120 * s))
    ctx.addLine(to: CGPoint(x: c.x + 180 * s, y: c.y - 120 * s))
    ctx.strokePath()
    return ctx.makeImage()!
}

func write(_ image: CGImage, _ path: String) {
    let dest = CGImageDestinationCreateWithURL(URL(fileURLWithPath: path) as CFURL, UTType.png.identifier as CFString, 1, nil)!
    CGImageDestinationAddImage(dest, image, nil)
    guard CGImageDestinationFinalize(dest) else { fatalError("could not write \(path)") }
}

/// iOS icons must not have an alpha channel: flatten onto opaque black.
func opaque(_ image: CGImage) -> CGImage {
    let ctx = CGContext(data: nil, width: image.width, height: image.height, bitsPerComponent: 8, bytesPerRow: 0,
                        space: cs, bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)!
    ctx.draw(image, in: CGRect(x: 0, y: 0, width: image.width, height: image.height))
    return ctx.makeImage()!
}

let dir = "App/Assets.xcassets/AppIcon.appiconset"
try! FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true)
try! #"{ "info" : { "author" : "xcode", "version" : 1 } }"#.write(toFile: "App/Assets.xcassets/Contents.json", atomically: true, encoding: .utf8)

var images = [#"    { "filename" : "ios-1024.png", "idiom" : "universal", "platform" : "ios", "size" : "1024x1024" }"#]
write(opaque(draw(mac: false, size: 1024)), "\(dir)/ios-1024.png")
for pt in [16, 32, 128, 256, 512] {
    for scale in [1, 2] {
        let name = "mac-\(pt)@\(scale)x.png"
        write(draw(mac: true, size: pt * scale), "\(dir)/\(name)")
        images.append(#"    { "filename" : "\#(name)", "idiom" : "mac", "scale" : "\#(scale)x", "size" : "\#(pt)x\#(pt)" }"#)
    }
}
let json = "{\n  \"images\" : [\n" + images.joined(separator: ",\n") + "\n  ],\n  \"info\" : { \"author\" : \"xcode\", \"version\" : 1 }\n}\n"
try! json.write(toFile: "\(dir)/Contents.json", atomically: true, encoding: .utf8)
print("wrote \(dir)")
