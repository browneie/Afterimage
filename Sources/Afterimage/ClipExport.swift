import AVFoundation

/// What Trim can save a clip as: what's installed, and what the clip has.
@MainActor
struct ExportOffer {
    var formats: [ExportFormat], addons: [Addon]
    /// The names of the clip's sound tracks, and the sounds to pick from (see SoundTracks.sources).
    var names: [String]
    var inputs: InputTrack?
    /// None while the blur add-on is off.
    var blur: [BlurPreset]
    var blurInstalled: Bool
    var sounds: [ClipSound] { SoundTracks.sources(names) }

    static func of(_ clip: URL) async -> ExportOffer {
        let s = Settings.shared
        return ExportOffer(formats: AddonStore.shared.formats, addons: AddonStore.shared.trimAddons, names: await SoundTracks.names(of: clip),
                           inputs: ClipTags.get(clip, .inputs).flatMap(InputTrack.init), blur: s.blur ? s.blurPresets : [], blurInstalled: BlurDownload.shared.installed)
    }
}

/// How Trim saves part of a clip, and the saving itself: for the overlay and the phone page.
/// (The Windows app's ClipExport.cs is the same.)
@MainActor
struct ClipExport {
    var format = ExportFormat.original
    var quality = 100
    /// Saves with this instead, and gets the picture as it is.
    var addon: Addon?
    /// The sound tracks to keep, as from SoundTracks.choose (nil keeps the clip's sound as it is).
    var sound: [Int]?
    var names: [String] = []
    var volumes: [Int: Int] = [:]
    var inputs: InputOverlay?
    var blur: BlurPreset?

    /// What takes a while, for the progress bar. nil when it only copies.
    var doing: String? {
        addon?.name ?? (blur != nil ? "Blurring" : inputs != nil ? "Drawing your keys" : format == .original ? nil : "Converting to \(format.label)")
    }
    /// Add-ons run to their end.
    var canStop: Bool { addon == nil && doing != nil }

    /// Saves `range` as a new file in the folder for it (see ClipFolders), and says which and in what format.
    func save(_ source: URL, range: CMTimeRange, progress: @escaping @MainActor (Double) -> Void) async throws -> (url: URL, format: ExportFormat) {
        let part = range.start.seconds...range.end.seconds
        if let addon {
            let dest = try ClipFolders.place(for: source, part: part, labels: [addon.label], ext: addon.extension).url
            try await withSound(addon.input == "sound" ? sound : nil, of: source) { try await AddonProgram.run(addon, on: $0, range: range, to: dest, progress: progress) }
            return (dest, format)
        }
        guard doing != nil else {
            let (dest, game, named) = try ClipFolders.place(for: source, part: part, labels: ["trimmed"])
            try await withSound(sound, of: source) { try await ClipTrimmer.trim($0, range: range, to: dest) }
            ClipTags.copy(from: source, to: dest, range: part)
            tag(dest, game, named)
            return (dest, format)
        }
        // Changing the picture means re-encoding: "Original" keeps the clip's own format and bitrate.
        let original = format == .original
        let format = original ? (await SoundTracks.isHEVC(source) ? .hevc : .h264) : format, quality = original ? 100 : quality
        let duration = (try? await AVURLAsset(url: source).load(.duration).seconds) ?? range.duration.seconds
        let whole = part.lowerBound < 0.05 && part.upperBound > duration - 0.05
        let (dest, game, named) = try ClipFolders.place(for: source, part: part, labels: (whole ? [] : ["trimmed"]) + (original ? [] : [format.label])
            + (inputs != nil ? ["keys"] : []) + (blur != nil ? ["blur"] : []), made: format == .uhd ? ClipFolders.upscaled : blur != nil ? ClipFolders.blur : nil)
        if format == .uhd, let track = try await AVURLAsset(url: source).loadTracks(withMediaType: .video).first {
            _ = try ClipConverter.uhdSize(try await track.load(.naturalSize)) // before a long blur, not after it
        }
        let speed = blur?.speed ?? 1
        // At another speed the new clip is its own length, so everything counts from its start.
        let shown = speed == 1 ? range : CMTimeRange(start: .zero, duration: CMTime(seconds: range.duration.seconds / speed, preferredTimescale: 60000))
        let keys = speed == 1 ? inputs : inputs.map { InputOverlay(track: $0.track.paced(from: part.lowerBound, speed: speed), keys: $0.keys, place: $0.place) }
        let convert = { (from: URL, picture: URL?, sound: URL?, done: Double) in
            try await ClipConverter.convert(from, range: shown, format: format, quality: quality, to: dest, inputs: keys, picture: picture, sound: sound) { progress(done + $0 * (1 - done)) }
        }
        try await withSound(sound, of: source) { from in
            guard let blur else { return try await convert(from, nil, nil, 0) }
            try await F0eBlur.render(source, range: range, preset: blur, heard: from, progress: { progress($0 * 0.9) }) { try await convert(from, $0, $1, 0.9) }
        }
        ClipTags.copy(from: source, to: dest, range: part, inputs: inputs == nil && speed == 1)
        tag(dest, game, named)
        if speed != 1 { ClipTags.set(dest, .marks, nil) } // their times are off now
        return (dest, format)
    }

    /// `named`: it has a name of its own, so a session's isn't noted on it.
    private func tag(_ dest: URL, _ game: String?, _ named: Bool) {
        ClipTags.set(dest, .game, game)
        if named { ClipTags.set(dest, .kind, nil) }
    }

    /// Runs `work` on `source`, or on a hidden copy of it with only the chosen sound, removed afterwards.
    private func withSound(_ choice: [Int]?, of source: URL, _ work: (URL) async throws -> Void) async throws {
        guard let choice else { return try await work(source) }
        let tmp = source.deletingLastPathComponent().appendingPathComponent(".sound-\(UUID().uuidString).\(source.pathExtension)")
        defer { try? FileManager.default.removeItem(at: tmp) }
        try await SoundTracks.rewrite(source, to: tmp, plan: SoundTracks.plan(for: choice, names: names), volumes: volumes)
        try await work(tmp)
    }
}

extension ClipExport {
    /// What a phone asked for, like "format=h264&quality=65&sounds=0,2&volumes=2:150&keys=1&blur=Default". nil when it
    /// names something that isn't offered.
    init?(asked: [String: String], offer: ExportOffer) {
        if let id = asked["addon"] {
            guard let a = offer.addons.first(where: { $0.id == id }) else { return nil }
            addon = a
        }
        if let id = asked["format"] {
            guard let f = ExportFormat(rawValue: id), offer.formats.contains(f) else { return nil }
            format = f
        }
        if let text = asked["quality"] {
            guard let q = Int(text), (0...100).contains(q) else { return nil }
            quality = q
        }
        names = offer.names
        if let text = asked["sounds"] {
            let on = text.split(separator: ",").map { Int($0) ?? -1 }, tracks = Set(offer.sounds.map(\.track))
            for pair in (asked["volumes"] ?? "").split(separator: ",") {
                let p = pair.split(separator: ":").compactMap { Int($0) }
                guard p.count == 2, tracks.contains(p[0]), (0...200).contains(p[1]) else { return nil }
                volumes[p[0]] = p[1]
            }
            guard tracks.isSuperset(of: on) else { return nil }
            sound = SoundTracks.choose(offer.sounds, on: Set(on), volumes: volumes)
        }
        if asked["keys"] != nil {
            guard let track = offer.inputs else { return nil }
            inputs = InputOverlay(track: track, keys: Settings.shared.inputKeys, place: Settings.shared.inputPlace)
        }
        if let name = asked["blur"] {
            guard offer.blurInstalled, let preset = offer.blur.first(where: { $0.name == name }) else { return nil }
            blur = preset
        }
    }
}
