import AppKit
import Carbon.HIToolbox

/// OBS Studio's or Streamlabs Desktop's settings that Afterimage has too (the welcome screen and Settings → General). nil for the ones
/// it doesn't have. (The Windows app's Recorders.cs has the same rules, and more recorders.)
struct Recorder: Identifiable {
    let name: String
    var replaySeconds: Int?, fps: Int?, mbps: Int?
    var quality: Quality?, resolution: Resolution?, codec: VideoCodec?
    var microphone: Bool?
    var folder: URL?
    var hotkeys: [HotkeyAction: Hotkey] = [:]
    var id: String { name }

    /// The ones on this Mac.
    static func find(in support: URL = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]) -> [Recorder] {
        func text(_ url: URL) -> String { (try? String(contentsOf: url, encoding: .utf8)) ?? "" }
        var found: [Recorder] = []
        let obs = support.appendingPathComponent("obs-studio")
        // Newer versions keep what's picked in user.ini.
        let picked = ["user.ini", "global.ini"].map { ini(text(obs.appendingPathComponent($0))) }.first { $0["Basic/ProfileDir"]?.isEmpty == false }
        if let picked, let dir = picked["Basic/ProfileDir"], !dir.contains("/"), dir != ".." {
            let profile = obs.appendingPathComponent("basic/profiles/\(dir)"), basic = text(profile.appendingPathComponent("basic.ini"))
            let scenes = picked["Basic/SceneCollectionFile"].map { $0.contains("/") ? "" : text(obs.appendingPathComponent("basic/scenes/\($0).json")) } ?? ""
            if !basic.isEmpty {
                found.append(read(basic, record: text(profile.appendingPathComponent("recordEncoder.json")), stream: text(profile.appendingPathComponent("streamEncoder.json")), scenes: scenes))
            }
        }
        let streamlabs = support.appendingPathComponent("slobs-client"), basic = text(streamlabs.appendingPathComponent("basic.ini"))
        if !basic.isEmpty {
            found.append(read(basic, record: text(streamlabs.appendingPathComponent("recordEncoder.json")), stream: text(streamlabs.appendingPathComponent("streamEncoder.json")), name: "Streamlabs Desktop"))
        }
        return found
    }

    /// `record` and `stream`: the advanced output's own files for its encoders. `scenes`: the scene collection, which has the microphone.
    /// They leave out what's still at its default, so those are here too.
    static func read(_ profile: String, record: String = "", stream: String = "", scenes: String = "", name: String = "OBS Studio") -> Recorder {
        let ini = ini(profile)
        func number(_ key: String) -> Int? { ini[key].flatMap { Int($0) } }
        func object(_ text: String) -> [String: Any] { (try? JSONSerialization.jsonObject(with: Data(text.utf8))) as? [String: Any] ?? [:] }
        var r = Recorder(name: name)
        let advanced = ini["Output/Mode"] == "Advanced", part = advanced ? "AdvOut/" : "SimpleOutput/"
        // "Same as the stream" has no recording encoder of its own.
        let own = advanced ? !["none", nil].contains(ini["AdvOut/RecEncoder"]) : !["Stream", nil].contains(ini["SimpleOutput/RecQuality"])
        let codec = ini[part + (own ? "RecEncoder" : advanced ? "Encoder" : "StreamEncoder")] ?? ""
        var kbps: Int?
        if advanced {
            let encoder = object(own ? record : stream)
            let usual = codec.contains("nvenc") ? 10000 : codec.contains("videotoolbox") ? 6000 : codec == "obs_x264" ? 2500 : nil
            switch (encoder["rate_control"] as? String ?? "CBR").uppercased() {
            case "CBR", "VBR", "ABR": kbps = encoder["bitrate"] as? Int ?? usual
            case "CRF": r.quality = (encoder["crf"] as? Int).map(closest)
            case "CQP": r.quality = closest(encoder["cqp"] as? Int ?? 20)
            default: break
            }
        } else if own {
            r.quality = ["Small": .high, "HQ": .veryHigh, "Lossless": .ultra][ini["SimpleOutput/RecQuality"] ?? ""]
        } else { kbps = number("SimpleOutput/VBitrate") ?? 6000 }
        r.mbps = kbps.flatMap { (1000...Quality.customMbpsRange.upperBound * 1000).contains($0) ? Int((Double($0) / 1000).rounded()) : nil }
        r.codec = codec.isEmpty || codec.contains("av1") || codec.contains("prores") ? nil : codec.contains("hevc") || codec.contains("265") ? .hevc : .h264
        r.replaySeconds = (number(part + "RecRBTime") ?? (ini[part + "RecRB"] == "true" ? 20 : nil)).flatMap { (5...3600).contains($0) ? $0 : nil }
        let fps: Double? = switch number("Video/FPSType") {
        case 1: number("Video/FPSInt").map(Double.init)
        case 2: number("Video/FPSNum").flatMap { n in number("Video/FPSDen").flatMap { $0 > 0 ? Double(n) / Double($0) : nil } }
        default: Double((ini["Video/FPSCommon"] ?? "30").prefix { $0 != " " })
        }
        r.fps = fps.flatMap { (10...Double(Settings.fpsRange.upperBound)).contains($0) ? Int($0.rounded()) : nil }
        if let height = number("Video/OutputCY"), height > 0 {
            r.resolution = Resolution(rawValue: height) ?? (height == number("Video/BaseCY") ? .native : nil)
        }
        let sources = object(scenes)
        if !sources.isEmpty {
            r.microphone = (1...4).contains { n in
                guard let mic = sources["AuxAudioDevice\(n)"] as? [String: Any], mic["muted"] as? Bool != true else { return false }
                return (mic["settings"] as? [String: Any])?["device_id"] as? String != "disabled"
            }
        }
        if let path = ini[part + (advanced ? "RecFilePath" : "FilePath")], path.hasPrefix("/") {
            var isFolder: ObjCBool = false
            if FileManager.default.fileExists(atPath: path, isDirectory: &isFolder), isFolder.boolValue { r.folder = URL(fileURLWithPath: path) }
        }
        r.hotkeys[.saveReplay] = hotkey(object(ini["Hotkeys/ReplayBuffer"] ?? "")["ReplayBuffer.Save"])
        r.hotkeys[.toggleRecording] = hotkey(object(ini["Hotkeys/OBSBasic.StartRecording"] ?? "")["bindings"])
        return r
    }

    /// OBS's 16 is what it calls "indistinguishable", 23 "high quality". Afterimage goes by bitrate, so it's the nearest level.
    private static func closest(_ level: Int) -> Quality { level <= 17 ? .veryHigh : level <= 23 ? .high : .medium }

    /// [{"option":true,"key":"OBS_KEY_F10"}]. With neither a modifier nor an F-key it would go off while typing.
    private static func hotkey(_ bindings: Any?) -> Hotkey? {
        guard let b = (bindings as? [[String: Any]])?.first, let name = (b["key"] as? String)?.dropFirst("OBS_KEY_".count), !name.isEmpty else { return nil }
        let code = keys[String(name)] ?? Hotkey.functionKeys.first { "F\($0.value)" == name }.map { Int($0.key) }
        let modifiers = [("control", controlKey), ("alt", optionKey), ("shift", shiftKey), ("command", cmdKey)].reduce(0) { b[$1.0] as? Bool == true ? $0 | $1.1 : $0 }
        guard let code, modifiers != 0 || Hotkey.functionKeys[UInt32(code)] != nil else { return nil }
        return Hotkey(keyCode: code, modifiers: modifiers, key: Hotkey.keyName(keyCode: UInt32(code), characters: String(name)))
    }

    private static let keys: [String: Int] = [
        "A": kVK_ANSI_A, "B": kVK_ANSI_B, "C": kVK_ANSI_C, "D": kVK_ANSI_D, "E": kVK_ANSI_E, "F": kVK_ANSI_F, "G": kVK_ANSI_G, "H": kVK_ANSI_H, "I": kVK_ANSI_I,
        "J": kVK_ANSI_J, "K": kVK_ANSI_K, "L": kVK_ANSI_L, "M": kVK_ANSI_M, "N": kVK_ANSI_N, "O": kVK_ANSI_O, "P": kVK_ANSI_P, "Q": kVK_ANSI_Q, "R": kVK_ANSI_R,
        "S": kVK_ANSI_S, "T": kVK_ANSI_T, "U": kVK_ANSI_U, "V": kVK_ANSI_V, "W": kVK_ANSI_W, "X": kVK_ANSI_X, "Y": kVK_ANSI_Y, "Z": kVK_ANSI_Z,
        "0": kVK_ANSI_0, "1": kVK_ANSI_1, "2": kVK_ANSI_2, "3": kVK_ANSI_3, "4": kVK_ANSI_4, "5": kVK_ANSI_5, "6": kVK_ANSI_6, "7": kVK_ANSI_7, "8": kVK_ANSI_8, "9": kVK_ANSI_9,
        "SPACE": kVK_Space, "HOME": kVK_Home, "END": kVK_End, "PAGEUP": kVK_PageUp, "PAGEDOWN": kVK_PageDown,
    ]

    private static func ini(_ text: String) -> [String: String] {
        var values: [String: String] = [:], section = ""
        for line in text.replacingOccurrences(of: "\u{FEFF}", with: "").split(whereSeparator: \.isNewline).map({ $0.trimmingCharacters(in: .whitespaces) }) {
            if line.hasPrefix("["), line.hasSuffix("]") { section = String(line.dropFirst().dropLast()) }
            else if let at = line.firstIndex(of: "=") { values["\(section)/\(line[..<at])"] = line[line.index(after: at)...].replacingOccurrences(of: "\\\\", with: "\\") }
        }
        return values
    }

    /// Shortcuts that no other action of Afterimage has already.
    @MainActor private func free(_ s: Settings) -> [(action: HotkeyAction, key: Hotkey)] {
        HotkeyAction.allCases.compactMap { action in
            guard let key = hotkeys[action], HotkeyAction.allCases.allSatisfy({ $0 == action || s.hotkey($0).keyCode != key.keyCode || s.hotkey($0).modifiers != key.modifiers }) else { return nil }
            return (action, key)
        }
    }

    /// What `apply` changes.
    @MainActor func changes(_ s: Settings) -> [(String, String)] {
        [resolution.map { ("Resolution", $0.label) }, fps.map { ("Frame rate", "\($0) fps") }, codec.map { ("Codec", $0.short) },
         mbps.map { ("Bitrate", "\($0) Mbps") }, quality.map { ("Quality", "\($0.label), the closest match") },
         microphone.map { ("Microphone", $0 ? "On" : "Off") }, replaySeconds.map { ("Replay length", formatDuration(Double($0))) }].compactMap { $0 }
            + free(s).map { ($0.action.label, $0.key.display) }
            + (folder.map { [("Clips folder", $0.path.replacingOccurrences(of: NSHomeDirectory(), with: "~"))] } ?? [])
    }

    @MainActor func apply(_ s: Settings) {
        if let resolution { s.resolution = resolution }
        if let fps { s.fps = fps; s.customFps = !Settings.presetFps.contains(fps) }
        if let codec { s.codec = codec }
        if let quality { s.quality = quality }
        if let mbps { s.customMbps = mbps; s.quality = .custom }
        if let microphone { s.microphone = microphone }
        if let replaySeconds { s.replaySeconds = replaySeconds }
        for (action, key) in free(s) { s.setHotkey(key, for: action) }
        if let folder { s.outputDirectory = folder }
    }
}
