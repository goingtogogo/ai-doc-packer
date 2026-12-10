// Renders every page of a PDF to PNG with Apple's own PDF engine (PDFKit + CoreGraphics).
//
// Run: swift spikes/scanned-pdf/render.swift <in.pdf> <out-dir> [dpi=150] [max-px=0]
//
// For each page it prints: page size, rotation, how many characters of text layer PDFKit
// finds (0 = scanned page, needs the vision model), output pixel size and render time.
// max-px > 0 caps the longest side. The provider has no stated per-image limit; the cap is a
// cost knob, since a bigger image costs more prompt tokens.
//
// This is the code a Rust port would follow (via objc2 bindings or a small helper binary):
// it only uses system frameworks, so nothing extra ships with the app.

import CoreGraphics
import Foundation
import ImageIO
import PDFKit
import UniformTypeIdentifiers

let args = CommandLine.arguments
guard args.count >= 3 else {
    print("usage: render.swift <in.pdf> <out-dir> [dpi=150] [max-px=0]")
    exit(2)
}
let inURL = URL(fileURLWithPath: args[1])
let outDir = URL(fileURLWithPath: args[2])
let dpi = args.count > 3 ? Double(args[3])! : 150
let maxPx = args.count > 4 ? Int(args[4])! : 0

guard let doc = PDFDocument(url: inURL) else {
    print("ERROR cannot open \(inURL.path) (not a PDF, or damaged)")
    exit(1)
}
if doc.isLocked {
    // A password-protected PDF: we never ask for passwords, so the file is skipped.
    print("ERROR locked (password-protected) PDF")
    exit(1)
}
try FileManager.default.createDirectory(at: outDir, withIntermediateDirectories: true)

let total = Date()
print("file=\(inURL.lastPathComponent) pages=\(doc.pageCount) dpi=\(Int(dpi)) max_px=\(maxPx)")
for i in 0..<doc.pageCount {
    let started = Date()
    guard let page = doc.page(at: i), let cgPage = page.pageRef else { continue }

    // Text layer check: a scanned page has no text objects, so this is empty.
    let textChars = (page.string ?? "").trimmingCharacters(in: .whitespacesAndNewlines).count

    // The crop box is what a viewer shows; /Rotate turns it. Swap width and height for
    // 90/270 so the PNG comes out upright.
    let box = cgPage.getBoxRect(.cropBox)
    let rotation = cgPage.rotationAngle
    let upright = rotation % 180 == 0
    let wPt = upright ? box.width : box.height
    let hPt = upright ? box.height : box.width
    var scale = dpi / 72
    if maxPx > 0 {
        scale = min(scale, Double(maxPx) / Double(max(wPt, hPt)))
    }
    let wPx = Int((wPt * scale).rounded())
    let hPx = Int((hPt * scale).rounded())

    let ctx = CGContext(
        data: nil, width: wPx, height: hPx, bitsPerComponent: 8, bytesPerRow: 0,
        space: CGColorSpace(name: CGColorSpace.sRGB)!,
        bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)!
    // PDF pages can be transparent: paint white first, or the PNG gets a black background.
    ctx.setFillColor(CGColor(gray: 1, alpha: 1))
    ctx.fill(CGRect(x: 0, y: 0, width: wPx, height: hPx))
    ctx.interpolationQuality = .high
    ctx.scaleBy(x: scale, y: scale)
    // getDrawingTransform applies /Rotate and moves the crop box to the origin.
    let target = CGRect(x: 0, y: 0, width: wPt, height: hPt)
    ctx.concatenate(cgPage.getDrawingTransform(.cropBox, rect: target, rotate: 0,
                                               preserveAspectRatio: true))
    ctx.drawPDFPage(cgPage)

    let outURL = outDir.appendingPathComponent(String(format: "page-%03d.png", i + 1))
    let dest = CGImageDestinationCreateWithURL(outURL as CFURL, UTType.png.identifier as CFString,
                                               1, nil)!
    CGImageDestinationAddImage(dest, ctx.makeImage()!, nil)
    guard CGImageDestinationFinalize(dest) else {
        print("ERROR cannot write \(outURL.path)")
        exit(1)
    }
    let bytes = (try? FileManager.default.attributesOfItem(atPath: outURL.path)[.size] as? Int) ?? 0
    let ms = Int(Date().timeIntervalSince(started) * 1000)
    print("page=\(i + 1) size_pt=\(Int(box.width))x\(Int(box.height)) rotate=\(rotation) "
        + "text_chars=\(textChars) png=\(wPx)x\(hPx) bytes=\(bytes) ms=\(ms)")
}
print("total_ms=\(Int(Date().timeIntervalSince(total) * 1000))")
