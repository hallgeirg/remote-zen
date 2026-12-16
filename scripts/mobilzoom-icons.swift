// Render the private client's vector mark in a temporary Xcode asset catalog.
import AppKit
let path = CommandLine.arguments[1]
let icons = URL(fileURLWithPath: path + "/App/Assets.xcassets/AppIcon.appiconset")
let source = try Data(contentsOf: URL(fileURLWithPath: path + "/Mobilzoom.svg"))
guard let mark = NSImage(data: source) else { fatalError("Missing icon") }
let catalog = try Data(contentsOf: icons.appendingPathComponent("Contents.json"))
let entries = (try JSONSerialization.jsonObject(with: catalog) as! [String: Any])["images"] as! [[String: String]]
for item in entries {
    let size = Int(item["size"]!.split(separator: "x")[0])! * (item["scale"] == "2x" ? 2 : 1)
    let mac = item["idiom"] == "mac"
    let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: size, pixelsHigh: size,
        bitsPerSample: 8, samplesPerPixel: mac ? 4 : 3, hasAlpha: mac, isPlanar: false,
        colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: bitmap)
    let width = CGFloat(size)
    let rect = CGRect(x: 0, y: 0, width: width, height: width)
    let frame = mac ? rect.insetBy(dx: width * 0.09, dy: width * 0.09) : rect
    if mac { NSBezierPath(roundedRect: frame, xRadius: width * 0.185, yRadius: width * 0.185).addClip() }
    mark.draw(in: frame)
    NSGraphicsContext.restoreGraphicsState()
    try bitmap.representation(using: .png, properties: [:])!.write(to: icons.appendingPathComponent(item["filename"]!))
}
