import CoreText
import Foundation

struct PlexFont {
    struct Faces {
        let sans, sansBold, mono, monoBold: PlexFont

        init(resources: URL?) throws {
            let directory = resources?.appendingPathComponent("web/fonts", isDirectory: true)
            sans = try PlexFont(directory, "ibm-plex-sans-400.woff2", "IBMPlexSans-Regular")
            sansBold = try PlexFont(directory, "ibm-plex-sans-700.woff2", "IBMPlexSans-Bold")
            mono = try PlexFont(directory, "ibm-plex-mono-400.woff2", "IBMPlexMono-Regular")
            monoBold = try PlexFont(directory, "ibm-plex-mono-700.woff2", "IBMPlexMono-Bold")
        }
    }

    enum Failure: LocalizedError, Equatable {
        case missing(String)
        case unreadable(String)
        case wrongFace(String)

        var errorDescription: String? {
            switch self {
            case .missing(let file): return "The font file \(file) is missing."
            case .unreadable(let file): return "Cannot read the font file \(file)."
            case .wrongFace(let file): return "The font file \(file) contains the wrong face."
            }
        }
    }

    private let base: CTFont

    // CoreText/CTFontManager.h: CTFontManagerCreateFontDescriptorsFromURL
    // CoreText/CTFont.h: CTFontCreateWithFontDescriptor, CTFontCopyPostScriptName, CTFontCopyAttribute
    private init(_ directory: URL?, _ file: String, _ postScriptName: String) throws {
        guard let url = directory?.appendingPathComponent(file),
              FileManager.default.fileExists(atPath: url.path) else { throw Failure.missing(file) }
        guard FileManager.default.isReadableFile(atPath: url.path),
              let faces = CTFontManagerCreateFontDescriptorsFromURL(url as CFURL) as? [CTFontDescriptor],
              let face = faces.first else { throw Failure.unreadable(file) }
        guard faces.count == 1,
              CTFontDescriptorCopyAttribute(face, kCTFontNameAttribute) as? String == postScriptName else {
            throw Failure.wrongFace(file)
        }
        base = CTFontCreateWithFontDescriptor(face, 0, nil)
        guard CTFontCopyPostScriptName(base) as String == postScriptName,
              let source = CTFontCopyAttribute(base, kCTFontURLAttribute) as? URL,
              source.resolvingSymlinksInPath() == url.resolvingSymlinksInPath() else {
            throw Failure.wrongFace(file)
        }
    }

    // CoreText/CTFont.h: CTFontCreateCopyWithAttributes
    func sized(_ size: CGFloat) -> CTFont {
        CTFontCreateCopyWithAttributes(base, size, nil, nil)
    }
}
