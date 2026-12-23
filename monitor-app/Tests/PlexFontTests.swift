import CoreText
import Foundation

@main
struct PlexFontTests {
    static func main() throws {
        let resources = URL(fileURLWithPath: "..", isDirectory: true).standardizedFileURL
        let fonts = resources.appendingPathComponent("web/fonts", isDirectory: true)
        let manager = FileManager.default
        let temporary = ProcessInfo.processInfo.environment["TMPDIR"] ?? NSTemporaryDirectory()
        let root = URL(fileURLWithPath: temporary, isDirectory: true).appendingPathComponent(UUID().uuidString)
        try manager.createDirectory(at: root, withIntermediateDirectories: true)
        var registered: [URL] = []
        defer {
            for url in registered { CTFontManagerUnregisterFontsForURL(url as CFURL, .process, nil) }
            try? manager.removeItem(at: root)
        }

        let faces: [(String, String, KeyPath<PlexFont.Faces, PlexFont>)] = [
            ("ibm-plex-sans-400.woff2", "IBMPlexSans-Regular", \.sans),
            ("ibm-plex-sans-700.woff2", "IBMPlexSans-Bold", \.sansBold),
            ("ibm-plex-mono-400.woff2", "IBMPlexMono-Regular", \.mono),
            ("ibm-plex-mono-700.woff2", "IBMPlexMono-Bold", \.monoBold)
        ]
        for (file, name, _) in faces {
            let url = fonts.appendingPathComponent(file)
            let copy = root.appendingPathComponent(file)
            try manager.copyItem(at: url, to: copy)
            var error: Unmanaged<CFError>?
            if CTFontManagerRegisterFontsForURL(copy as CFURL, .process, &error) {
                registered.append(copy)
            } else {
                guard let failure = error?.takeRetainedValue() else { throw CocoaError(.fileReadUnknown) }
                let code = CFErrorGetCode(failure)
                guard CFErrorGetDomain(failure) as String == kCTFontManagerErrorDomain as String,
                      code == CTFontManagerError.duplicatedName.rawValue ||
                      code == CTFontManagerError.alreadyRegistered.rawValue else { throw failure }
            }
            let other = CTFontCreateWithName(name as CFString, 14, nil)
            expect(CTFontCopyPostScriptName(other) as String == name, "existing face for \(file)")
            let source = CTFontCopyAttribute(other, kCTFontURLAttribute) as? URL
            expect(source != nil && source?.resolvingSymlinksInPath() != url.resolvingSymlinksInPath(),
                   "existing copy outside the bundle for \(file)")
        }

        try invalidFiles(from: fonts, root: root)
        let bundled = try PlexFont.Faces(resources: resources)
        for (file, name, key) in faces {
            let url = fonts.appendingPathComponent(file).resolvingSymlinksInPath()
            for size: CGFloat in [13, 14, 16, 20, 28] {
                for scale: CGFloat in [1, 1.25, 1.5, 2] {
                    let face = bundled[keyPath: key].sized(size * scale)
                    expect(CTFontGetSize(face) == size * scale, "point size for \(file)")
                    expect(CTFontCopyPostScriptName(face) as String == name, "PostScript name for \(file)")
                    let source = CTFontCopyAttribute(face, kCTFontURLAttribute) as? URL
                    expect(source?.resolvingSymlinksInPath() == url, "bundled source for \(name)")
                }
            }
        }
    }

    private static func invalidFiles(from fonts: URL, root: URL) throws {
        let manager = FileManager.default
        let directory = root.appendingPathComponent("web/fonts", isDirectory: true)
        try manager.createDirectory(at: directory, withIntermediateDirectories: true)
        let file = "ibm-plex-sans-400.woff2"
        let url = directory.appendingPathComponent(file)

        func reject(_ expected: PlexFont.Failure) throws {
            do {
                _ = try PlexFont.Faces(resources: root)
                expect(false, "accepted \(expected)")
            } catch let failure as PlexFont.Failure {
                expect(failure == expected, "expected \(expected), got \(failure)")
                expect(failure.localizedDescription.contains(file), "alert names \(file)")
            }
        }

        try reject(.missing(file))
        try manager.copyItem(at: fonts.appendingPathComponent("ibm-plex-sans-700.woff2"), to: url)
        try reject(.wrongFace(file))
        try Data().write(to: url, options: .atomic)
        try reject(.unreadable(file))
    }
}
