// Draws the app icon: the 照 glyph on a rust-red (bengara) rounded square with
// a faint lattice, on a transparent canvas. Run with
//   swift packaging/render-icon.swift out.png
// then build the icon set with scripts/make-icons.sh. CoreGraphics keeps the
// alpha channel, which the usual SVG thumbnailers on macOS do not.
import AppKit
import CoreText
import ImageIO
import UniformTypeIdentifiers

let out = CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : "icon.png"
let size = 1024
let space = CGColorSpace(name: CGColorSpace.sRGB)!
let ctx = CGContext(
    data: nil, width: size, height: size, bitsPerComponent: 8, bytesPerRow: 0,
    space: space, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!

// The plate: macOS icons leave a transparent margin around a rounded square.
let plate = CGRect(x: 64, y: 64, width: 896, height: 896)
let path = CGPath(roundedRect: plate, cornerWidth: 200, cornerHeight: 200, transform: nil)
ctx.saveGState()
ctx.addPath(path)
ctx.clip()
let colors = [
    CGColor(colorSpace: space, components: [0xB2 / 255.0, 0x43 / 255.0, 0x2F / 255.0, 1])!,
    CGColor(colorSpace: space, components: [0x7E / 255.0, 0x2A / 255.0, 0x1E / 255.0, 1])!,
] as CFArray
let gradient = CGGradient(colorsSpace: space, colors: colors, locations: [0, 1])!
ctx.drawLinearGradient(gradient, start: CGPoint(x: 512, y: 960), end: CGPoint(x: 512, y: 64), options: [])

// A lattice: four columns, three rows, barely there.
ctx.setStrokeColor(CGColor(colorSpace: space, components: [1, 1, 1, 0.18])!)
ctx.setLineWidth(22)
for x in [288.0, 512.0, 736.0] {
    ctx.move(to: CGPoint(x: x, y: 160)); ctx.addLine(to: CGPoint(x: x, y: 864))
}
for y in [400.0, 624.0] {
    ctx.move(to: CGPoint(x: 160, y: y)); ctx.addLine(to: CGPoint(x: 864, y: y))
}
ctx.strokePath()

// The glyph, centred on the plate by its ink bounds.
let font = CTFontCreateWithName("HiraMinProN-W6" as CFString, 560, nil)
let attributes: [NSAttributedString.Key: Any] = [
    .font: font,
    .foregroundColor: CGColor(colorSpace: space, components: [1, 1, 1, 1])!,
]
let line = CTLineCreateWithAttributedString(NSAttributedString(string: "照", attributes: attributes))
let ink = CTLineGetImageBounds(line, ctx)
ctx.textPosition = CGPoint(
    x: plate.midX - ink.midX,
    y: plate.midY - ink.midY)
CTLineDraw(line, ctx)
ctx.restoreGState()

let image = ctx.makeImage()!
let url = URL(fileURLWithPath: out) as CFURL
let dest = CGImageDestinationCreateWithURL(url, UTType.png.identifier as CFString, 1, nil)!
CGImageDestinationAddImage(dest, image, nil)
CGImageDestinationFinalize(dest)
print("wrote \(out)")
