#!/bin/bash
# Draws every icon file from Resources/icon.svg: the Mac app's, the Windows app's, the README's and the picture
# in the Windows installer. Run it on a Mac after changing the logo.
set -euo pipefail
cd "$(dirname "$0")"
SET="$(mktemp -d)/AppIcon.iconset"; mkdir "$SET"
cat > "$SET/../draw.swift" <<'SWIFT'
import AppKit

let set = URL(fileURLWithPath: CommandLine.arguments[1])
let logo = NSImage(contentsOfFile: "Resources/icon.svg")!

func png(_ width: Int, _ height: Int, _ draw: () -> Void) -> Data {
    let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: width, pixelsHigh: height, bitsPerSample: 8, samplesPerPixel: 4,
                               hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
    NSGraphicsContext.current!.imageInterpolation = .high
    draw()
    NSGraphicsContext.current!.flushGraphics()
    return rep.representation(using: .png, properties: [:])!
}

/// The logo in a square. `margin` is a share of the size: Mac icons have some air around them, Windows ones don't.
func icon(_ size: Int, margin: Double = 0) -> Data {
    png(size, size) { logo.draw(in: NSRect(x: 0, y: 0, width: size, height: size).insetBy(dx: Double(size) * margin, dy: Double(size) * margin)) }
}

try icon(1024, margin: 0.098).write(to: URL(fileURLWithPath: "docs/icon.png"))
for size in [16, 32, 128, 256, 512] {
    try icon(size, margin: 0.098).write(to: set.appendingPathComponent("icon_\(size)x\(size).png"))
    try icon(size * 2, margin: 0.098).write(to: set.appendingPathComponent("icon_\(size)x\(size)@2x.png"))
}

// An .ico is a list of sizes and offsets, then the PNGs.
let sizes = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256], pictures = sizes.map { icon($0) }
var ico = Data()
func number<T: FixedWidthInteger>(_ value: T) { withUnsafeBytes(of: value.littleEndian) { ico.append(contentsOf: $0) } }
[0, 1, UInt16(sizes.count)].forEach(number)
var offset = 6 + 16 * sizes.count
for (size, picture) in zip(sizes, pictures) {
    [UInt8(size % 256), UInt8(size % 256), 0, 0].forEach(number) // 0 means 256
    [UInt16(1), 32].forEach(number)
    [UInt32(picture.count), UInt32(offset)].forEach(number)
    offset += picture.count
}
pictures.forEach { ico.append($0) }
try ico.write(to: URL(fileURLWithPath: "windows/Assets/App.ico"))

try png(492, 942) {
    NSColor(srgbRed: 0x20 / 255, green: 0x24 / 255, blue: 0x24 / 255, alpha: 1).setFill()
    NSRect(x: 0, y: 0, width: 492, height: 942).fill()
    logo.draw(in: NSRect(x: 121, y: 430, width: 250, height: 250))
    let center = NSMutableParagraphStyle(); center.alignment = .center
    ("Afterimage" as NSString).draw(in: NSRect(x: 0, y: 300, width: 492, height: 70), withAttributes: [
        .font: NSFont.systemFont(ofSize: 48, weight: .bold), .foregroundColor: NSColor.white, .paragraphStyle: center])
}.write(to: URL(fileURLWithPath: "windows/Assets/Setup.png"))
SWIFT
swift "$SET/../draw.swift" "$SET"
iconutil -c icns "$SET" -o Resources/AppIcon.icns
rm -rf "$(dirname "$SET")"
