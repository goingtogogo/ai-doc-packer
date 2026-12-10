// Builds edge-case PDFs from sample-scanned.pdf into an output folder (not committed):
//
//   rotated.pdf  page 1 carries /Rotate 90, as a sideways scan saved by a phone app would
//   locked.pdf   needs a password to open ("synthetic")
//   mixed.pdf    page 1 has a real text layer, page 2 is the scanned page (a scan appended
//                to a typed letter)
//
// Run: swift spikes/scanned-pdf/make_variants.swift <sample-scanned.pdf> <out-dir>

import AppKit
import Foundation
import PDFKit

let args = CommandLine.arguments
guard args.count == 3, let source = PDFDocument(url: URL(fileURLWithPath: args[1])) else {
    print("usage: make_variants.swift <sample-scanned.pdf> <out-dir>")
    exit(2)
}
let outDir = URL(fileURLWithPath: args[2])
try FileManager.default.createDirectory(at: outDir, withIntermediateDirectories: true)

func fresh() -> PDFDocument { PDFDocument(url: URL(fileURLWithPath: args[1]))! }

// rotated.pdf
let rotated = fresh()
rotated.page(at: 0)!.rotation = 90
rotated.write(to: outDir.appendingPathComponent("rotated.pdf"))

// locked.pdf: a user password means nobody can open it without the password.
source.write(to: outDir.appendingPathComponent("locked.pdf"), withOptions: [
    .userPasswordOption: "synthetic", .ownerPasswordOption: "synthetic-owner",
])

// mixed.pdf: draw a text page with a real text layer, then append scanned page 2.
let textPDF = outDir.appendingPathComponent("text-page.tmp.pdf")
var box = CGRect(x: 0, y: 0, width: 595, height: 842)
let ctx = CGContext(textPDF as CFURL, mediaBox: &box, nil)!
ctx.beginPDFPage(nil)
NSGraphicsContext.current = NSGraphicsContext(cgContext: ctx, flipped: false)
("SYNTHETIC - NOT A REAL DOCUMENT\nCover letter typed in a word processor." as NSString)
    .draw(at: CGPoint(x: 64, y: 740),
          withAttributes: [.font: NSFont(name: "Helvetica", size: 14)!])
ctx.endPDFPage()
ctx.closePDF()
let mixed = PDFDocument(url: textPDF)!
mixed.insert(fresh().page(at: 1)!, at: 1)
mixed.write(to: outDir.appendingPathComponent("mixed.pdf"))
try FileManager.default.removeItem(at: textPDF)

print("wrote rotated.pdf, locked.pdf, mixed.pdf to \(outDir.path)")
