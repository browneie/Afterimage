import Foundation

/// The folders in the clips folder: one per game, named as in the overlay, and "Sessions", "Blur" and
/// "Upscaled". Clips without a game are in the clips folder itself. (The Windows app's ClipFolders.cs has the same rules.)
enum ClipFolders {
    static let sessions = "Sessions", blur = "Blur", upscaled = "Upscaled"
    /// An empty hidden file in the folders Afterimage made, so it never lists or cleans up others, like a backup folder.
    static let mark = ".afterimage"

    static func isOurs(_ folder: URL) -> Bool { FileManager.default.fileExists(atPath: folder.appendingPathComponent(mark).path) }

    /// The clips folder and the ones Afterimage made in it.
    static func all(in root: URL) -> [URL] {
        let inside = (try? FileManager.default.contentsOfDirectory(at: root, includingPropertiesForKeys: nil, options: [.skipsHiddenFiles])) ?? []
        return [root] + inside.filter(isOurs)
    }

    static func files(in root: URL, _ keys: [URLResourceKey]) -> [URL] {
        all(in: root).flatMap { (try? FileManager.default.contentsOfDirectory(at: $0, includingPropertiesForKeys: keys, options: [.skipsHiddenFiles])) ?? [] }
    }

    /// The folder for a game's clips, or nil for the clips folder itself.
    static func name(for game: String?) -> String? {
        guard let name = game.map(Settings.fileName), !name.isEmpty else { return nil }
        return [sessions, blur, upscaled].contains { $0.caseInsensitiveCompare(name) == .orderedSame } ? name + " (game)" : name // sessions can be set to delete themselves
    }

    /// The folder with this name, made if it isn't there yet.
    static func make(_ name: String?, in root: URL) throws -> URL {
        let folder = name.map { root.appendingPathComponent($0, isDirectory: true) } ?? root
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        if name != nil, !isOurs(folder) { try Data().write(to: folder.appendingPathComponent(mark)) }
        return folder
    }

    /// Where something made from `clip` goes. Next to it, when it isn't in the clips folder. `made`: `blur` or `upscaled`,
    /// which the clip can be already.
    static func home(for clip: URL, game: String?, made: String? = nil, in root: URL) throws -> URL {
        let now = clip.deletingLastPathComponent().standardizedFileURL, root = root.standardizedFileURL
        let inside = now.path != root.path
        guard !inside || now.deletingLastPathComponent().path == root.path && isOurs(now) else { return now }
        let had = inside ? now.lastPathComponent : ""
        return try make(had == upscaled ? had : made ?? (had == blur ? had : name(for: game)), in: root)
    }

    /// The file to save `part` (seconds) of `clip` in, and the game it's from. What's made from a session is `named` like a
    /// clip saved at that moment: "Roblox 2026-12-30 at 18.22.19.mp4".
    /// `root` and `prefix` (a game's name as one for a file) are the ones from Settings, except in the self-test.
    @MainActor
    static func place(for clip: URL, part: ClosedRange<Double>, labels: [String], ext: String? = nil, made: String? = nil, in root: URL? = nil,
                      prefix: ((String) -> String?)? = nil) throws -> (url: URL, game: String?, named: Bool) {
        let parent = clip.deletingLastPathComponent()
        let game = ClipTags.get(clip, .games).flatMap(ClipGames.init)?.most(in: part) ?? ClipItem(url: clip, date: .now).game
        let home = try home(for: clip, game: game, made: made, in: root ?? Settings.shared.outputDirectory)
        guard parent.lastPathComponent == sessions, isOurs(parent) else {
            return (ClipTrimmer.outputURL(for: clip, label: labels.joined(separator: ", "), ext: ext, in: home), game, false)
        }
        let start = ClipTags.get(clip, .span).flatMap(ClipSpan.init).map { Date(timeIntervalSince1970: Double($0.start) / 1000) }
            ?? (try? clip.resourceValues(forKeys: [.creationDateKey]))?.creationDate ?? Date()
        let name = "\(game.flatMap { prefix?($0) ?? Settings.shared.clipPrefix(forApp: $0) } ?? "Replay") \(Cleanup.stamp(start + part.lowerBound)).\(clip.pathExtension)"
        return (ClipTrimmer.outputURL(for: home.appendingPathComponent(name), label: labels.filter { $0 != "trimmed" }.joined(separator: ", "), ext: ext), game, true)
    }
}
