// Builds sample-scanned.pdf: a synthetic, image-only "scanned" PDF with no text layer.
//
// Run: swift spikes/scanned-pdf/make_scanned_pdf.swift [out.pdf]
//
// Each page is drawn as text into a bitmap first, then only that bitmap goes into the PDF.
// So the PDF has no text objects at all, like a real scan. Every page is stamped SYNTHETIC
// and all names and numbers are invented.
//
// To look like a scan, the bitmap is slightly rotated, grey rather than white, and has
// speckle noise. Page 1 ends with a line of 7 pt small print holding a number, like the
// small print on a real form, to see what render resolution keeps it readable.
// Page 2 is A4 landscape, to check renderers keep each page's own size.

import CoreGraphics
import CoreText
import Foundation

let scanDPI: CGFloat = 200  // a typical "document" setting on a home scanner
let pointsPerInch: CGFloat = 72

struct PageSpec {
    let widthPt: CGFloat  // PDF page size in points (A4 = 595 x 842)
    let heightPt: CGFloat
    let skewDegrees: CGFloat  // a scan is never quite straight
    let lines: [String]
    let smallPrint: String  // drawn at 7 pt under the main text; "" for none
}

let pages = [
    PageSpec(
        widthPt: 595, heightPt: 842, skewDegrees: 1.2,
        lines: [
            "SYNTHETIC - NOT A REAL DOCUMENT",
            "",
            "HMRC",
            "P60 End of Year Certificate",
            "Tax year 2024 to 2025",
            "",
            "Employee: Alex Example",
            "Employer: Example Ltd",
            "Pay in this employment: 31,250.00",
            "Tax deducted: 3,744.00",
            "Date issued: 20 May 2025",
            "",
            "Page 1 of 2",
        ],
        smallPrint: "Employer PAYE reference 123/XA45678. Keep for 22 months."),
    PageSpec(
        widthPt: 842, heightPt: 595, skewDegrees: -0.8,
        lines: [
            "SYNTHETIC - NOT A REAL DOCUMENT",
            "",
            "Notes for the employee",
            "Keep this certificate. You may need it to claim",
            "tax credits or to check your tax code.",
            "",
            "Page 2 of 2",
        ],
        smallPrint: ""),
]

/// Draws one page's text into a greyscale bitmap at scanDPI, with skew and noise.
func scanPage(_ spec: PageSpec) -> CGImage {
    let scale = scanDPI / pointsPerInch
    let w = Int(spec.widthPt * scale)
    let h = Int(spec.heightPt * scale)
    let ctx = CGContext(
        data: nil, width: w, height: h, bitsPerComponent: 8, bytesPerRow: 0,
        space: CGColorSpaceCreateDeviceGray(), bitmapInfo: CGImageAlphaInfo.none.rawValue)!

    // Off-white paper.
    ctx.setFillColor(gray: 0.93, alpha: 1)
    ctx.fill(CGRect(x: 0, y: 0, width: w, height: h))

    // Skew the whole page around its centre.
    ctx.translateBy(x: CGFloat(w) / 2, y: CGFloat(h) / 2)
    ctx.rotate(by: spec.skewDegrees * .pi / 180)
    ctx.translateBy(x: -CGFloat(w) / 2, y: -CGFloat(h) / 2)

    let font = CTFontCreateWithName("Helvetica" as CFString, 14 * scale, nil)
    let bold = CTFontCreateWithName("Helvetica-Bold" as CFString, 16 * scale, nil)
    let ink = CGColor(gray: 0.12, alpha: 1)
    var y = CGFloat(h) - 72 * scale
    for (i, line) in spec.lines.enumerated() {
        let attrs: [NSAttributedString.Key: Any] = [
            NSAttributedString.Key(kCTFontAttributeName as String): i == 0 ? bold : font,
            NSAttributedString.Key(kCTForegroundColorAttributeName as String): ink,
        ]
        let ctLine = CTLineCreateWithAttributedString(
            NSAttributedString(string: line, attributes: attrs))
        ctx.textPosition = CGPoint(x: 64 * scale, y: y)
        CTLineDraw(ctLine, ctx)
        y -= 24 * scale
    }
    if !spec.smallPrint.isEmpty {
        let small = CTFontCreateWithName("Helvetica" as CFString, 7 * scale, nil)
        let attrs: [NSAttributedString.Key: Any] = [
            NSAttributedString.Key(kCTFontAttributeName as String): small,
            NSAttributedString.Key(kCTForegroundColorAttributeName as String): ink,
        ]
        ctx.textPosition = CGPoint(x: 64 * scale, y: y)
        CTLineDraw(CTLineCreateWithAttributedString(
            NSAttributedString(string: spec.smallPrint, attributes: attrs)), ctx)
    }

    // Speckle noise, from a fixed seed so the page images are the same on every run.
    // (The PDF bytes still differ: Quartz stamps a CreationDate we cannot turn off.)
    ctx.resetClip()
    var seed: UInt64 = 39
    func next() -> UInt64 {
        seed = seed &* 6_364_136_223_846_793_005 &+ 1_442_695_040_888_963_407
        return seed >> 33
    }
    for _ in 0..<(w * h / 400) {
        let x = CGFloat(next() % UInt64(w))
        let yy = CGFloat(next() % UInt64(h))
        ctx.setFillColor(gray: CGFloat(next() % 60) / 100, alpha: 1)
        ctx.fill(CGRect(x: x, y: yy, width: 2, height: 2))
    }
    return ctx.makeImage()!
}

let outPath = CommandLine.arguments.count > 1
    ? CommandLine.arguments[1]
    : URL(fileURLWithPath: #filePath).deletingLastPathComponent()
        .appendingPathComponent("sample-scanned.pdf").path

let info: [CFString: Any] = [
    kCGPDFContextTitle: "SYNTHETIC scanned P60 (spike #39)",
    kCGPDFContextCreator: "spikes/scanned-pdf/make_scanned_pdf.swift",
]
var firstBox = CGRect(x: 0, y: 0, width: pages[0].widthPt, height: pages[0].heightPt)
guard let pdf = CGContext(URL(fileURLWithPath: outPath) as CFURL, mediaBox: &firstBox,
                          info as CFDictionary) else {
    fatalError("cannot create \(outPath)")
}
for spec in pages {
    var box = CGRect(x: 0, y: 0, width: spec.widthPt, height: spec.heightPt)
    let boxData = Data(bytes: &box, count: MemoryLayout<CGRect>.size) as CFData
    pdf.beginPDFPage([kCGPDFContextMediaBox: boxData] as CFDictionary)
    // The bitmap fills the page: 200 dpi pixels drawn into 72 dpi points.
    pdf.draw(scanPage(spec), in: box)
    pdf.endPDFPage()
}
pdf.closePDF()
print("wrote \(outPath) (\(pages.count) pages, image only, \(Int(scanDPI)) dpi)")
