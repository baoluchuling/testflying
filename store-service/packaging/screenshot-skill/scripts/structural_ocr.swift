// Build outside the Skill directory; see references/runner.md.
import Foundation
import ImageIO
import Vision

func fail(_ message: String) -> Never {
    FileHandle.standardError.write(Data((message + "\n").utf8))
    exit(1)
}

guard CommandLine.arguments.count == 2 || CommandLine.arguments.count == 3 else {
    fail("Usage: vision-ocr IMAGE_PATH [LANGUAGE]")
}
let imageURL = URL(fileURLWithPath: CommandLine.arguments[1])
guard let source = CGImageSourceCreateWithURL(imageURL as CFURL, nil),
      let image = CGImageSourceCreateThumbnailAtIndex(source, 0, [kCGImageSourceCreateThumbnailFromImageAlways: true, kCGImageSourceThumbnailMaxPixelSize: 1200, kCGImageSourceCreateThumbnailWithTransform: true] as CFDictionary) else {
    fail("Unable to decode OCR image")
}
// Keep the main dispatch queue available for Vision language/model callbacks.
DispatchQueue.global(qos: .userInitiated).async {
    let request = VNRecognizeTextRequest()
    request.recognitionLevel = .fast
    request.usesLanguageCorrection = false
    if #available(macOS 13.0, *) {
        request.automaticallyDetectsLanguage = false
    }
    do {
        do {
            let language = "en-US"
            let supported = try request.supportedRecognitionLanguages()
            guard let match = supported.first(where: { $0 == language || $0.hasPrefix(language + "-") }) else {
                fail("Requested OCR language unsupported at fast recognition level")
            }
            request.recognitionLanguages = [match]
        }
        try VNImageRequestHandler(cgImage: image, options: [:]).perform([request])
        let lines = (request.results ?? []).compactMap { $0.topCandidates(1).first?.string }
        let data = try JSONSerialization.data(withJSONObject: ["lines": lines, "actual_recognition_language": "en-US", "requested_ui_language": CommandLine.arguments.count == 3 ? CommandLine.arguments[2] : "unspecified", "purpose": "structural-readiness-only"], options: [.sortedKeys])
        FileHandle.standardOutput.write(data)
        FileHandle.standardOutput.write(Data("\n".utf8))
        exit(0)
    } catch {
        // Framework errors can contain paths/data; expose only a fixed diagnostic.
        fail("Vision OCR recognition failed")
    }
}
dispatchMain()
