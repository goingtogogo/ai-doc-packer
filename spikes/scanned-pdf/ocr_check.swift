// Checks a rendered PNG is readable, using macOS's on-device text recognition (Vision).
//
// Run: swift spikes/scanned-pdf/ocr_check.swift <page.png> [expected words...]
//
// This is only a stand-in for "would the vision model be able to read it?", so the spike
// needs no live provider call. Nothing leaves the machine. Prints each expected word as
// FOUND or MISSING, and exits 1 if any is missing.

import Foundation
import Vision

let args = CommandLine.arguments
guard args.count >= 2 else {
    print("usage: ocr_check.swift <page.png> [expected words...]")
    exit(2)
}
let request = VNRecognizeTextRequest()
request.recognitionLevel = .accurate
let handler = VNImageRequestHandler(url: URL(fileURLWithPath: args[1]))
try handler.perform([request])
let text = (request.results ?? [])
    .compactMap { $0.topCandidates(1).first?.string }
    .joined(separator: "\n")

var missing = 0
for word in args.dropFirst(2) {
    let found = text.localizedCaseInsensitiveContains(word)
    if !found { missing += 1 }
    print("\(found ? "FOUND  " : "MISSING") \(word)")
}
print("ocr_lines=\(request.results?.count ?? 0)")
exit(missing == 0 ? 0 : 1)
