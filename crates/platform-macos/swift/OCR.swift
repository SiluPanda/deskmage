// Apple Vision text recognition, on device.
//
// Rust hands over the pixels of a frame that has already been through the
// secure-field mask (only a `MaskedFrame` can reach this call).

import CoreGraphics
import Foundation
import Vision

/// Recognize text in a BGRA (`format` 0) or 8-bit gray (`format` 1) image.
/// `fast` selects Vision's fast recognizer (no language model), which also
/// steps in where the accurate one cannot run. Returns JSON
/// `[{"text","confidence","x","y","w","h"}]` with boxes normalized to the
/// image, origin top-left; or a JSON error.
@_cdecl("od_ocr_recognize")
public func od_ocr_recognize(
    _ pixels: UnsafePointer<UInt8>?, _ width: Int32, _ height: Int32, _ stride: Int,
    _ format: Int32, _ fast: Bool, _ len: UnsafeMutablePointer<Int>?
) -> UnsafeMutablePointer<UInt8>? {
    guard let pixels, width > 0, height > 0 else { return odError("backend", "empty image", len) }
    let w = Int(width), h = Int(height)
    let gray = format == 1
    guard stride >= w * (gray ? 1 : 4) else { return odError("backend", "bad stride", len) }
    // Wrap the caller's pixels without copying; they outlive this call.
    guard let provider = CGDataProvider(
        dataInfo: nil, data: pixels, size: stride * h, releaseData: { _, _, _ in })
    else { return odError("backend", "could not wrap the pixels", len) }
    let space = gray ? CGColorSpaceCreateDeviceGray() : CGColorSpaceCreateDeviceRGB()
    let info: CGBitmapInfo = gray
        ? CGBitmapInfo(rawValue: CGImageAlphaInfo.none.rawValue)
        : CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)
    guard let image = CGImage(
        width: w, height: h, bitsPerComponent: 8, bitsPerPixel: gray ? 8 : 32, bytesPerRow: stride,
        space: space, bitmapInfo: info, provider: provider, decode: nil, shouldInterpolate: false,
        intent: .defaultIntent)
    else { return odError("backend", "could not make an image", len) }

    let handler = VNImageRequestHandler(cgImage: image, options: [:])
    func read(_ level: VNRequestTextRecognitionLevel) throws -> [VNRecognizedTextObservation] {
        let request = VNRecognizeTextRequest()
        request.recognitionLevel = level
        request.usesLanguageCorrection = level == .accurate
        try handler.perform([request])
        return request.results ?? []
    }
    let found: [VNRecognizedTextObservation]
    do {
        // Not every Mac can run the accurate one: a virtual one with macOS
        // 27 could not.
        if !fast, let accurate = try? read(.accurate) {
            found = accurate
        } else {
            found = try read(.fast)
        }
    } catch {
        return odError("backend", "text recognition failed: \(error.localizedDescription)", len)
    }
    var out = JSONWriter()
    out.beginArray()
    for obs in found {
        guard let best = obs.topCandidates(1).first else { continue }
        let b = obs.boundingBox  // normalized, origin bottom-left
        out.beginObject()
        out.field("text", best.string)
        out.field("confidence", Double(best.confidence))
        out.field("x", Double(b.minX))
        out.field("y", Double(1 - b.maxY))
        out.field("w", Double(b.width))
        out.field("h", Double(b.height))
        out.endObject()
    }
    out.endArray()
    return odBuffer(out.out, len)
}
