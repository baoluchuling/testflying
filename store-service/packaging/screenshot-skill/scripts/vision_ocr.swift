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
      let image = CGImageSourceCreateImageAtIndex(source, 0, nil) else {
    fail("Unable to decode OCR image")
}
// Keep the main dispatch queue available for Vision language/model callbacks.
DispatchQueue.global(qos: .userInitiated).async {
    let request = VNRecognizeTextRequest()
    request.recognitionLevel = .accurate
    request.usesLanguageCorrection = true
    if #available(macOS 13.0, *) {
        request.automaticallyDetectsLanguage = true
    }
    do {
        if CommandLine.arguments.count == 3 {
            let language = CommandLine.arguments[2]
            let supported = try request.supportedRecognitionLanguages()
            if let match = supported.first(where: { $0 == language || $0.hasPrefix(language + "-") }) {
                request.recognitionLanguages = [match]
            }
        }
        try VNImageRequestHandler(cgImage: image, options: [:]).perform([request])
        let lines = (request.results ?? []).compactMap { $0.topCandidates(1).first?.string }
        let data = try JSONSerialization.data(withJSONObject: ["lines": lines], options: [.sortedKeys])
        FileHandle.standardOutput.write(data)
        FileHandle.standardOutput.write(Data("\n".utf8))
        exit(0)
    } catch {
        // Framework errors can contain paths/data; expose only a fixed diagnostic.
        fail("Vision OCR recognition failed")
    }
}
dispatchMain()
