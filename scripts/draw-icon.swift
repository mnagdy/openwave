// See docs/interface.md for regeneration instructions.
import AppKit

let root = URL(fileURLWithPath: "assets")
let icons = root.appendingPathComponent("OpenWave.iconset")
try FileManager.default.createDirectory(at: icons, withIntermediateDirectories: true)
let space = CGColorSpace(name: CGColorSpace.sRGB)!
func color(_ rgb: Int, _ a: CGFloat = 1) -> CGColor {
    CGColor(colorSpace: space, components: [CGFloat(rgb >> 16) / 255,
        CGFloat(rgb >> 8 & 255) / 255, CGFloat(rgb & 255) / 255, a])!
}

func render(_ size: Int) throws -> Data {
    let c = CGContext(data: nil, width: size, height: size, bitsPerComponent: 8,
        bytesPerRow: 0, space: space, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    let scale = CGFloat(size) / 1024
    c.scaleBy(x: scale, y: scale)
    func gradient(_ colors: [CGColor], _ from: CGPoint, _ to: CGPoint) {
        let g = CGGradient(colorsSpace: space, colors: colors as CFArray, locations: nil)!
        c.drawLinearGradient(g, start: from, end: to, options: [.drawsBeforeStartLocation, .drawsAfterEndLocation])
    }
    let tile = CGPath(roundedRect: CGRect(x: 100, y: 100, width: 824, height: 824),
        cornerWidth: 190, cornerHeight: 190, transform: nil)
    c.saveGState()
    c.setShadow(offset: CGSize(width: 0, height: -15 * scale), blur: 24 * scale, color: color(0x001038, 0.32))
    c.addPath(tile); c.setFillColor(color(0x153bde)); c.fillPath()
    c.restoreGState()
    c.addPath(tile); c.clip()
    gradient([color(0x21d8ff),color(0x087bfa),color(0x3136de),color(0x24119b)],
        CGPoint(x: 280, y: 965), CGPoint(x: 740, y: 52))
    func wave(_ y: CGFloat, _ left: CGFloat, _ right: CGFloat, _ end: CGFloat, _ colors: [CGColor]) {
        c.saveGState()
        c.move(to: CGPoint(x: 60, y: y))
        c.addCurve(to: CGPoint(x: 964,y: end), control1: CGPoint(x: 395,y: left), control2: CGPoint(x: 607,y: right))
        c.addLine(to: CGPoint(x: 964,y: 0)); c.addLine(to: CGPoint(x: 60,y: 0))
        c.closePath(); c.clip()
        gradient(colors, CGPoint(x: 90,y: 460), CGPoint(x: 930,y: 390))
        c.restoreGState()
    }
    wave(620, 960, 105, 660, [color(0x0645df,0.42),color(0x4935f1,0.3),color(0xaa84ff,0.9)])
    wave(405, 125, 810, 557, [color(0x32eaff,0.84),color(0x07d4ff,0.32),color(0x3734fb,0.84)])
    wave(490, 713, 57, 415, [color(0x9affff,0.7),color(0x00a7ff,0.8),color(0x5043fb,0.4)])
    wave(329, 33, 521, 309, [color(0x0070fa,0.95),color(0x3d3df1,0.68),color(0xb568ff,0.7)])
    c.addPath(tile); c.setLineWidth(9); c.setStrokeColor(color(0xffffff,0.28)); c.strokePath()
    c.setShadow(offset: CGSize(width: 0, height: -9 * scale), blur: 13 * scale, color: color(0x041575,0.38))
    c.setLineCap(.round)
    c.setLineWidth(size <= 32 ? 74 : 63)
    c.setStrokeColor(color(0xffffff))
    let bars: [CGFloat] = size <= 32 ? [56,230,420,148,50] : [44,170,365,214,442,178,44]
    for (i, height) in bars.enumerated() {
        let x = 512 + CGFloat(i - bars.count/2) * (size <= 32 ? 126 : 96)
        c.move(to: CGPoint(x: x, y: 512 - height/2))
        c.addLine(to: CGPoint(x: x, y: 512 + height/2))
    }
    c.strokePath()
    return NSBitmapImageRep(cgImage: c.makeImage()!).representation(using: .png, properties: [:])!
}
for points in [16,32,128,256,512] {
    for scale in 1...2 {
        let data = try render(points * scale)
        let suffix = scale == 2 ? "@2x" : ""
        try data.write(to: icons.appendingPathComponent("icon_\(points)x\(points)\(suffix).png"))
        if points == 32 && scale == 2 { try data.write(to: root.appendingPathComponent("Sidebar.png")) }
        if points == 512 && scale == 2 { try data.write(to: root.appendingPathComponent("OpenWave.png")) }
    }
}
let process = Process()
process.executableURL = URL(fileURLWithPath: "/usr/bin/iconutil")
process.arguments = ["-c", "icns", icons.path]
try process.run()
process.waitUntilExit()
exit(process.terminationStatus)
