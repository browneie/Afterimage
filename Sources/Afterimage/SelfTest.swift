import Foundation
import AppKit
import AVFoundation
import ImageIO
import CoreMedia
import VideoToolbox

/// `Afterimage --selftest <dir>`: exercises encoder → replay buffer → clip writer and the live recorder
/// with synthetic frames and audio, then inspects the resulting files. No screen permission needed.
enum SelfTest {
    static func run(dir: URL) -> Int32 {
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let clipURL = dir.appendingPathComponent("selftest-replay.mp4")
        let recURL = dir.appendingPathComponent("selftest-recording.mp4")
        try? FileManager.default.removeItem(at: clipURL)
        try? FileManager.default.removeItem(at: recURL)

        let fps = 60, w = 1280, h = 720, seconds = 5
        let router = MediaRouter()
        router.replay.duration = 3
        router.bufferReplay = true
        let discord = AudioTrack.app("Discord") // an app with a track of its own (AAC, like AppTap's)
        let recorder = LiveRecorder(url: recURL, tracks: [.system, .mic, discord])
        router.recorder = recorder
        // What a crash 4 seconds in would leave behind, and a recording on a drive that counts as full.
        let crashURL = dir.appendingPathComponent("selftest-crash.mp4"), fullURL = dir.appendingPathComponent("selftest-full.mp4")
        for u in [crashURL, fullURL] { try? FileManager.default.removeItem(at: u) }
        let full = LiveRecorder(url: fullURL, tracks: [], reserve: .max)
        nonisolated(unsafe) var problems = 0
        full.onProblem = { _ in problems += 1 }

        let encoder: VideoEncoder
        do {
            encoder = try VideoEncoder(width: w, height: h, fps: fps, codec: .h264, bitrate: 8_000_000) { router.video($0); full.appendVideo(EncodedFrame($0)) }
        } catch { print("FAIL encoder: \(error)"); return 1 }
        recorder.requestKeyframe = { encoder.forceKeyframe() }
        guard let pool = encoder.pixelBufferPool else { print("FAIL no pool"); return 1 }

        // SCK-style audio: 48 kHz float32 non-interleaved stereo.
        var asbd = AudioStreamBasicDescription(
            mSampleRate: 48_000, mFormatID: kAudioFormatLinearPCM,
            mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked | kAudioFormatFlagIsNonInterleaved,
            mBytesPerPacket: 4, mFramesPerPacket: 1, mBytesPerFrame: 4, mChannelsPerFrame: 2,
            mBitsPerChannel: 32, mReserved: 0)
        var afmt: CMAudioFormatDescription?
        CMAudioFormatDescriptionCreate(allocator: nil, asbd: &asbd, layoutSize: 0, layout: nil,
                                       magicCookieSize: 0, magicCookie: nil, extensions: nil, formatDescriptionOut: &afmt)
        let chunk = 1024
        var audioFrame: Int64 = 0
        let pcmFormat = AVAudioFormat(cmAudioFormatDescription: afmt!)
        let systemSound = SoundCompressor(), micSound = SoundCompressor() // as CaptureEngine does it
        guard let appEncoder = try? AACTrackEncoder(input: pcmFormat) else { print("FAIL AAC encoder"); return 1 }
        let base = CMClockGetTime(CMClockGetHostTimeClock())

        for i in 0..<(fps * seconds) {
            let pts = base + CMTime(value: CMTimeValue(i), timescale: CMTimeScale(fps))
            var pb: CVPixelBuffer?
            CVPixelBufferPoolCreatePixelBuffer(nil, pool, &pb)
            guard let pb else { print("FAIL pixel buffer"); return 1 }
            fill(pb, luma: UInt8(16 + (i * 3) % 220))
            encoder.encode(pb, pts: pts)

            while Double(audioFrame) / 48_000 < Double(i + 1) / Double(fps) {
                let apts = base + CMTime(value: audioFrame, timescale: 48_000)
                if let s = makeAudio(fmt: afmt!, frames: chunk, startFrame: audioFrame, pts: apts, hz: 440)?.deepCopyAudio(),
                   let m = makeAudio(fmt: afmt!, frames: chunk, startFrame: audioFrame, pts: apts, hz: 660)?.deepCopyAudio() {
                    for packets in systemSound.compress(s) { router.audio(packets, .system) }
                    for packets in micSound.compress(m) { router.audio(packets, .mic) }
                    if let app = makeAudio(fmt: afmt!, frames: chunk, startFrame: audioFrame, pts: apts, hz: 880),
                       let pcm = AVAudioPCMBuffer(pcmFormat: pcmFormat, frameCapacity: AVAudioFrameCount(chunk)) {
                        pcm.frameLength = AVAudioFrameCount(chunk)
                        CMSampleBufferCopyPCMDataIntoAudioBufferList(app, at: 0, frameCount: Int32(chunk), into: pcm.mutableAudioBufferList)
                        for sample in appEncoder.encode(pcm, pts: apts) { router.audio(sample, discord) }
                    }
                } else { print("FAIL audio copy"); return 1 }
                audioFrame += Int64(chunk)
            }
            if i == fps * 4 { try? FileManager.default.copyItem(at: recURL, to: crashURL) }
            usleep(UInt32(1_000_000 / fps)) // feed in real time for the live recorder
        }
        encoder.flush()

        let buffered = router.replay.bufferedSeconds
        let done = DispatchSemaphore(value: 0)
        nonisolated(unsafe) var failed = false
        ClipWriter.write(router.replay.snapshot(), to: clipURL) { r in
            if case .failure(let e) = r { print("FAIL clip: \(e)"); failed = true }
            done.signal()
        }
        done.wait()
        router.recorder = nil
        recorder.finish { r in
            if case .failure(let e) = r { print("FAIL recording: \(e)"); failed = true }
            done.signal()
        }
        done.wait()
        full.finish { r in
            if case .failure(let e) = r { print("FAIL recording on a full drive: \(e)"); failed = true }
            done.signal()
        }
        done.wait()
        if failed { return 1 }
        let crashed = wait { (try? await AVURLAsset(url: crashURL).load(.duration).seconds) ?? 0 }
        print(String(format: "after a crash at 4 s: %.1f s left; full drive: told %d time(s)", crashed, problems))
        if crashed < 1.5 || problems != 1 { print("FAIL interrupted recordings"); failed = true }
        if formatDuration(59) != "59s" || formatDuration(754) != "12:34" || formatDuration(5403) != "1:30:03" { print("FAIL durations"); failed = true }

        print(String(format: "buffered %.2fs (replay length 3s)", buffered))
        for url in [clipURL, recURL] {
            if !inspect(url, audioTracks: 3) || !checkNames(url, ["All sound", "Mic", "Discord"]) || !marksWarmUp(url, tracks: 3) { failed = true }
        }

        // Mixing the mic in: the first track becomes "All sound + Mic", the mic and the app keep their own.
        for url in [clipURL, recURL] {
            let sem = DispatchSemaphore(value: 0)
            nonisolated(unsafe) var mixError: Error?
            Task { do { try await SoundTracks.mixMic(url) } catch { mixError = error }; sem.signal() }
            sem.wait()
            if let mixError { print("FAIL mixing the mic in \(url.lastPathComponent): \(mixError)"); failed = true; continue }
            print("after mixing the mic in:", terminator: " ")
            if !inspect(url, audioTracks: 3) || !checkNames(url, ["All sound + Mic", "Mic", "Discord"]) { failed = true }
        }
        if !testSounds(recURL) { failed = true }
        if !testTrim(recURL) { failed = true }
        if !testConvert(recURL) { failed = true }
        if !MainActor.assumeIsolated({ testFolders(dir: dir) }) { failed = true }
        if !testShare(recURL) { failed = true }
        if !testShrink(recURL) { failed = true }
        if !testCleanup(dir: dir) { failed = true }
        if !testLog(dir: dir) { failed = true }
        if !testWhatsNew() { failed = true }
        if !testMenuBarIcon() { failed = true }
        if !testTrimHandles() { failed = true }
        if !testHotkeys() { failed = true }
        if !testWelcome(dir: dir) { failed = true }
        if !testSoundTiming(dir: dir) { failed = true }
        for codec in [VideoCodec.h264, .hevc] where !testLongReplay(dir: dir, codec: codec) { failed = true }
        if !testGames(dir: dir) { failed = true }
        if !testTwins(dir: dir) { failed = true }
        if !testMarks(dir: dir) { failed = true }
        if !testMkv(dir: dir) { failed = true }
        if !testSessionNote() { failed = true }
        if !testBlurRules() { failed = true }
        if !testStopping(recURL, dir: dir) { failed = true }
        if !testQueue() { failed = true }
        if !testMarksWhileSaving(recURL, dir: dir) { failed = true }
        if !testBackup(dir: dir) { failed = true }
        if !testRename(dir: dir) { failed = true }
        if !testAddons(recURL, dir: dir) { failed = true }
        if !testMediaPlayer() { failed = true }
        if !testInputs(recURL) { failed = true }
        if !testPictures(recURL) { failed = true }
        if !testPhone(recURL, dir: dir) { failed = true }
        return failed ? 1 : 0
    }

    /// The input overlay: a clip's keys survive being stored and trimmed, and drawing them changes only their corner.
    private static func testInputs(_ source: URL) -> Bool {
        var ok = true
        let w = InputKey.w.bit, click = InputKey.left.bit
        let track = InputTrack([.init(t: 0, mask: 0), .init(t: 1.25, mask: w), .init(t: 2, mask: w | click), .init(t: 3.5, mask: 0)])
        let part = track.part(from: 1.5, to: 3)
        if track.text != "0.0,yq.2,ku.1ky,15o.0" || InputTrack(track.text) != track || InputTrack("junk") != nil { print("FAIL inputs: stored text \(track.text)"); ok = false }
        if track.mask(at: 1.2) != 0 || track.mask(at: 1.25) != w || track.mask(at: 9) != 0 { print("FAIL inputs: wrong keys at a time"); ok = false }
        if part?.changes != [.init(t: 0, mask: w), .init(t: 0.5, mask: w | click)] || track.part(from: 4, to: 5) != nil { print("FAIL inputs: trimming"); ok = false }

        // Notes with only the first 13 keys are what earlier versions wrote; Forward is the last one there is.
        if InputKey.usual != 8191 || InputTrack([.init(t: 0, mask: InputKey.forward.bit)]).text != "0.8vn08w" { print("FAIL inputs: bits"); ok = false }
        for (keys, want) in inputLayouts {
            let l = InputLayout(keys.reduce(0) { $0 | $1.bit })
            let got = l.keys.map { "\($0.key):\(Int($0.x)),\(Int($0.y)),\(Int($0.width))" }.joined(separator: " ") + " \(Int(l.columns))x\(Int(l.rows))" + (l.mouse ? " mouse" : "")
            if got != want { print("FAIL inputs: laid out as \(got), not \(want)"); ok = false }
        }
        let corners = InputPlace.allCases.map { $0.corner(CGSize(width: 20, height: 10), in: CGSize(width: 100, height: 50), margin: 4) }
        if corners != [CGPoint(x: 4, y: 36), CGPoint(x: 40, y: 36), CGPoint(x: 76, y: 36), CGPoint(x: 4, y: 4), CGPoint(x: 76, y: 4)] { print("FAIL inputs: places \(corners)"); ok = false }

        let recorder = InputRecorder()
        recorder.note(w, at: 10) // no game in front: ignored
        recorder.watching = true
        recorder.note(w, at: 11); recorder.note(w, at: 11.01)
        recorder.watching = false
        recorder.note(w, at: 12)
        if recorder.track(from: 10.5, to: 13)?.changes != [.init(t: 0, mask: 0), .init(t: 0.5, mask: w), .init(t: 1.5, mask: 0)] {
            print("FAIL inputs: recorded outside a game"); ok = false
        }

        let dest = ClipTrimmer.outputURL(for: source, label: "keys")
        let changed: (corner: Double, rest: Double)? = wait {
            do {
                try await ClipConverter.convert(source, range: CMTimeRange(start: .zero, duration: CMTime(value: 3, timescale: 1)), format: .h264,
                                                quality: 100, to: dest, inputs: InputOverlay(track: track)) { _ in }
                // The middle of a frame: on the edge between two, rounding could pick a different one in each file.
                let a = try await gray(source, at: 2.508), b = try await gray(dest, at: 2.508)
                var corner = 0.0, rest = 0.0
                for y in 0..<a.h { for x in 0..<a.w {
                    let d = Double(abs(Int(a.px[y * a.w + x]) - Int(b.px[y * b.w + x])))
                    if x < a.w * 3 / 10, y > a.h * 7 / 10 { corner += d } else { rest += d }
                } }
                let n = Double(a.w * a.h)
                return (corner / (n * 0.09), rest / (n * 0.91))
            } catch { print("FAIL inputs: \(error)"); return nil }
        }
        if let changed {
            print(String(format: "keys drawn: corner changed by %.1f, the rest by %.1f (of 255)", changed.corner, changed.rest))
            // Re-encoding alone moves a flat picture by 2 to 3; the keys move their corner by about 14.
            if changed.corner < 8 || changed.rest > 5 { print("FAIL inputs: drawing"); ok = false }
        } else { ok = false }
        if !inspect(dest, audioTracks: 3) { ok = false }
        try? FileManager.default.removeItem(at: dest)
        return ok
    }

    private static func gray(_ url: URL, at t: Double) async throws -> (px: [UInt8], w: Int, h: Int) {
        let gen = AVAssetImageGenerator(asset: AVURLAsset(url: url))
        gen.requestedTimeToleranceBefore = .zero
        gen.requestedTimeToleranceAfter = .zero
        let image = try await gen.image(at: CMTime(seconds: t, preferredTimescale: 600)).image
        var px = [UInt8](repeating: 0, count: image.width * image.height)
        CGContext(data: &px, width: image.width, height: image.height, bitsPerComponent: 8, bytesPerRow: image.width,
                  space: CGColorSpaceCreateDeviceGray(), bitmapInfo: 0)!.draw(image, in: CGRect(x: 0, y: 0, width: image.width, height: image.height))
        return (px, image.width, image.height)
    }

    /// Save frame and Save as GIF: a full-size picture, and a loop of the right length; too long a GIF is refused.
    private static func testPictures(_ source: URL) -> Bool {
        var ok = true
        let frame: URL? = waitForMain { try? await FrameSaver.save(source, at: CMTime(value: 5, timescale: 4)) }
        let size = frame.flatMap { CGImageSourceCreateWithURL($0 as CFURL, nil) }.flatMap { CGImageSourceCreateImageAtIndex($0, 0, nil) }.map { ($0.width, $0.height) }
        let natural: CGSize? = wait { try? await AVURLAsset(url: source).loadTracks(withMediaType: .video).first?.load(.naturalSize) }
        print("frame saved: \(frame?.lastPathComponent ?? "none"), \(size.map { "\($0.0)×\($0.1)" } ?? "unreadable")")
        if size == nil || size!.0 != Int(natural?.width ?? 0) || size!.1 != Int(natural?.height ?? 0) { print("FAIL save frame"); ok = false }
        if let frame { try? FileManager.default.removeItem(at: frame) }

        return ok
    }

    /// Phone access only answers with the right key, and only with files the gallery lists.
    private static func testPhone(_ source: URL, dir: URL) -> Bool {
        let clips = dir.appendingPathComponent("phone"), fm = FileManager.default
        try? fm.removeItem(at: clips)
        try? fm.createDirectory(at: clips, withIntermediateDirectories: true)
        let name = "Replay 2026-01-02 at 03.04.05.mp4"
        try? fm.copyItem(at: source, to: clips.appendingPathComponent(name))
        try? Data("secret".utf8).write(to: clips.appendingPathComponent("notes.txt"))
        try? Data("secret".utf8).write(to: dir.appendingPathComponent("Replay outside.mp4"))
        ClipTags.set(clips.appendingPathComponent(name), .favorite, "1")
        let site = PhoneSite(key: "k3y", dir: clips, prefixes: [])
        func missing(_ t: String) -> Bool { if case .missing = site.answer(t) { return true }; return false }
        var ok = true
        for t in ["/", "/clips", "/wrong/clips", "//clips", "/k3y", "/k3y/clip/notes.txt", "/k3y/clip/..%2FReplay%20outside.mp4", "/k3y/clip/../Replay%20outside.mp4",
                  "/k3y/clip/.DS_Store", "/k3y/clip/", "/k3y/thumb/nope.mp4", "/k3y/nothing"] where !missing(t) { print("FAIL phone: answered \(t)"); ok = false }
        let encoded = name.addingPercentEncoding(withAllowedCharacters: .alphanumerics)!
        if case .file(let url, "video/mp4", true) = site.answer("/k3y/clip/\(encoded)?download"), url.lastPathComponent == name {} else { print("FAIL phone: clip"); ok = false }
        if case .data(let jpeg, "image/jpeg") = site.answer("/k3y/thumb/\(encoded)"), jpeg.count > 100 {} else { print("FAIL phone: thumbnail"); ok = false }
        if case .data(let json, _) = site.answer("/k3y/clips"), let rows = try? JSONSerialization.jsonObject(with: json) as? [[String: Any]],
           rows.count == 1, rows[0]["file"] as? String == name, rows[0]["favorite"] as? Bool == true {} else { print("FAIL phone: list"); ok = false }

        // Trimming: a new clip with its own bookmarks, the original untouched, and nothing for a wrong request.
        // It's renamed, so only its note says it's a clip.
        let renamed = clips.appendingPathComponent("insane clutch.mp4"), saved = clips.appendingPathComponent("insane clutch (trimmed).mp4"), url = "/k3y/trim/insane%20clutch.mp4"
        try? fm.copyItem(at: source, to: renamed)
        ClipTags.set(renamed, .favorite, nil)
        ClipTags.set(renamed, .kind, "replay")
        ClipTags.set(renamed, .marks, "200-600,1500-2500")
        ClipTags.set(renamed, .span, "1000000-1003000")
        let before = try? Data(contentsOf: renamed)
        func act(_ t: String, post: Bool = true) -> PhoneSite.Answer { waitForMain { await site.act(t, post: post) ?? .missing } }
        func object(_ a: PhoneSite.Answer) -> [String: Any]? { if case .data(let d, _) = a { return try? JSONSerialization.jsonObject(with: d) as? [String: Any] }; return nil }
        /// Starts a save and follows it to its end, the way the page does.
        func save(_ t: String) -> [String: Any]? {
            guard var state = object(act(t)), let id = state["id"] as? String else { return nil }
            while state["file"] == nil, state["problem"] == nil { state = object(act("/k3y/saving/\(id)", post: false)) ?? ["problem": "lost it"] }
            return state
        }
        for t in ["/wrong/trim/insane%20clutch.mp4?from=1&to=2", "/k3y/trim/nope.mp4?from=1&to=2", "/k3y/trim/..%2FReplay%20outside.mp4?from=1&to=2", "/k3y/clip/insane%20clutch.mp4?from=1&to=2", "/k3y/stop/1", "/k3y/options/insane%20clutch.mp4"] {
            if case .missing = act(t) {} else { print("FAIL phone: did \(t)"); ok = false }
        }
        for q in ["", "?from=2", "?from=2&to=1", "?from=-1&to=2", "?from=nan&to=2", "?from=500&to=600", "?from=1&to=2&format=exe", "?from=1&to=2&quality=101", "?from=1&to=2&sounds=9",
                  "?from=1&to=2&sounds=1&volumes=1:900", "?from=1&to=2&keys=1", "?from=1&to=2&blur=nope", "?from=1&to=2&addon=nope"] {
            if case .problem = act(url + q) {} else { print("FAIL phone: took \(q)"); ok = false }
        }
        if case .missing = act(url + "?from=1&to=2", post: false), missing(url + "?from=1&to=2"), !fm.fileExists(atPath: saved.path) {} else { print("FAIL phone: saved without asking to"); ok = false }
        let offered = object(act("/k3y/options/insane%20clutch.mp4", post: false))
        if (offered?["sounds"] as? [Any])?.count != 2 || offered?["keys"] as? Bool != false || (offered?["formats"] as? [[String: Any]])?.first?["id"] as? String != "original" { print("FAIL phone: options \(offered ?? [:])"); ok = false }
        let trimmed = save(url + "?from=1&to=2.0")
        if trimmed?["file"] as? String != saved.lastPathComponent || trimmed?["listed"] as? Bool != true { print("FAIL phone: trim \(trimmed ?? [:])"); ok = false }
        // Without its sound, and as another format when that's offered.
        let quiet = save(url + "?from=1&to=2&sounds=")?["file"] as? String
        let tracks: Int = wait { (try? await AVURLAsset(url: clips.appendingPathComponent(quiet ?? "")).loadTracks(withMediaType: .audio).count) ?? -1 }
        if tracks != 0 { print("FAIL phone: \(tracks) sound tracks in a clip without sound"); ok = false }
        let one = waitForMain { () -> String in
            var offer = await ExportOffer.of(renamed)
            offer.formats = [.original, .hevc]
            offer.inputs = InputTrack([.init(t: 0, mask: InputKey.w.bit)])
            guard let e = ClipExport(asked: ["format": "hevc", "quality": "40", "sounds": "1", "volumes": "1:150", "keys": "1"], offer: offer), e.volumes == [1: 150], e.canStop,
                  ClipExport(asked: ["format": "h264"], offer: offer) == nil else { return "not understood" }
            do {
                let (url, _) = try await e.save(renamed, range: CMTimeRange(start: CMTime(value: 1, timescale: 1), duration: CMTime(value: 1, timescale: 1))) { _ in }
                let sounds = await SoundTracks.names(of: url), hevc = await SoundTracks.isHEVC(url)
                return "\(url.lastPathComponent) \(sounds.count) \(hevc)"
            } catch { return "\(error)" }
        }
        if one != "insane clutch (trimmed, HEVC, keys).mp4 1 true" { print("FAIL phone: every option at once gave \(one)"); ok = false }
        let length: Double = wait { (try? await AVURLAsset(url: saved).load(.duration).seconds) ?? 0 }
        if abs(length - 1) > 0.15 || ClipTags.get(saved, .marks) != "500-1000" || ClipTags.get(saved, .span) != "1001000-1002000-copy" || (try? Data(contentsOf: renamed)) != before {
            print("FAIL phone: trimmed clip is \(length) s, bookmarks \(ClipTags.get(saved, .marks) ?? "none")"); ok = false
        }
        if case .data(let json, _) = site.answer("/k3y/clips"), let rows = try? JSONSerialization.jsonObject(with: json) as? [[String: Any]], let row = rows.first(where: { $0["file"] as? String == saved.lastPathComponent }),
           row["copy"] as? Bool == true, row["seconds"] as? Double == 1, row["marks"] as? [[Double]] == [[0.5, 1]] {} else { print("FAIL phone: the trimmed clip isn't listed right"); ok = false }
        // A favourite outlives auto-cleanup.
        let later = Date().addingTimeInterval(400 * 86_400)
        if Cleanup.run(in: clips, olderThan: 1, now: later, remove: { _ in }).count != 0 { print("FAIL cleanup took a favourite"); ok = false }
        try? fm.removeItem(at: clips)
        try? fm.removeItem(at: dir.appendingPathComponent("Replay outside.mp4"))
        print("phone access: \(ok ? "ok" : "failed")")
        return ok
    }

    /// The picked player opens clips; one that's gone, or none, means the Mac's own choice.
    private static func testMediaPlayer() -> Bool {
        let usual = NSWorkspace.shared.urlForApplication(toOpen: .mpeg4Movie)
        let ok = MediaPlayer.app(for: "") == usual && MediaPlayer.app(for: "not.installed") == usual
            && MediaPlayer.apps.allSatisfy { MediaPlayer.app(for: MediaPlayer.id($0)).map(MediaPlayer.id) == MediaPlayer.id($0) }
        print(ok ? "media player: ok" : "FAIL media player")
        return ok
    }

    /// Add-ons get exactly the pictures and sound they ask for, their errors reach the user, and a list or a manifest can't
    /// name files outside their folder. A script stands in for one: the real ones are tested in afterimage-addons.
    private static func testAddons(_ source: URL, dir: URL) -> Bool {
        let folder = dir.appendingPathComponent("addons"), fm = FileManager.default
        try? fm.removeItem(at: folder)
        defer { try? fm.removeItem(at: folder) }
        func make(_ id: String, _ more: String, _ script: String) -> Addon? {
            let home = folder.appendingPathComponent(id)
            try? fm.createDirectory(at: home, withIntermediateDirectories: true)
            try? Data(#"{"id":"\#(id)","name":"Test","version":"1.0.0","author":"a","description":"d","place":"clip","button":"B",\#(more)}"#.utf8).write(to: home.appendingPathComponent("addon.json"))
            fm.createFile(atPath: home.appendingPathComponent("run").path, contents: Data("#!/bin/bash\n\(script)\n".utf8), attributes: [.posixPermissions: 0o755])
            return AddonProgram.installed(in: folder).first { $0.id == id }
        }
        let part = CMTimeRange(start: CMTime(value: 1, timescale: 1), duration: CMTime(value: 2, timescale: 1)), dest = dir.appendingPathComponent("selftest-addon.bin")
        func run(_ a: Addon?) -> (Int64, String) {
            try? fm.removeItem(at: dest)
            guard let a else { return (-1, "not installed") }
            let error: String = wait { do { try await AddonProgram.run(a, on: source, range: part, to: dest, in: folder) { _ in }; return "" } catch { return error.localizedDescription } }
            return ((try? fm.attributesOfItem(atPath: dest.path))?[.size] as? Int64 ?? 0, error)
        }
        let copy = #"while [ "$1" != --output ]; do shift; done; cat > "$2""#
        var ok = true
        func check(_ good: Bool, _ what: String) { if !good { print("FAIL add-ons: \(what)"); ok = false } }
        let frames = run(make("frames", #""input":"frames","extension":"bin","width":160,"fps":10"#, copy))
        check(frames.0 == 160 * 90 * 4 * 20, "20 small pictures, got \(frames)")
        let sound = run(make("sound", #""input":"sound","extension":"bin""#, copy))
        check(abs(sound.0 - 48_000 * 2 * 8) < 48_000 / 10 * 8, "2 seconds of sound, got \(sound)")
        let clip = run(make("clip", #""input":"clip","extension":"bin""#, #"echo progress 0.5; [ "$1 $3 $4 $5 $6" = "--clip --start 1.0 --end 3.0" ] && [ -f "$2" ] && echo ok > "$8""#))
        check(clip.0 == 3, "a clip's path and times, got \(clip)")
        check(run(make("broken", #""input":"frames","extension":"bin""#, "echo first >&2; echo Too dark. >&2; exit 1")) == (0, "Too dark."), "its own error message")
        check(run(make("empty", #""input":"clip","extension":"bin""#, "true")).1.contains("didn't make"), "one that makes nothing")
        check(run(make("short", #""input":"clip","extension":"bin","maxSeconds":1"#, copy)).1.contains("up to 1 seconds"), "a part that's too long")
        check(make("bad", #""input":"clip","extension":"../x""#, copy) == nil, "an extension with a path in it")
        check(make("part", #""feature":"keys""#, copy) == nil, "a part of Afterimage has \"place\": \"settings\"")
        check(((try? fm.contentsOfDirectory(atPath: dir.path)) ?? []).allSatisfy { !$0.hasPrefix(".addon-") }, "left its temporary files")
        func listed(_ id: String, _ url: String) -> String {
            #"{"id":"\#(id)","name":"N","version":"1.0.0","author":"a","description":"d","place":"trim","formats":["h264"],"mac":{"url":"\#(url)","sha256":"","size":1}}"#
        }
        let good = "https://raw.githubusercontent.com/browneie/afterimage-addons/main/downloads/"
        let list = "{\"blur\":{},\"addons\":[" + [listed("fine", good + "a.zip"), listed("../up", good + "a.zip"), listed("away", "https://example.com/a.zip"), listed("dots", good + "../../../x/a.zip")].joined(separator: ",") + "]}"
        check((try? AddonProgram.listed(in: Data(list.utf8)))?.map(\.id) == ["fine"], "the list")
        try? fm.removeItem(at: dest)
        print("add-ons: \(ok ? "ok" : "failed")")
        return ok
    }

    /// Re-encoding the recording to H.264 and HEVC at low, middle and top quality: every file intact and
    /// full length. (The synthetic frames are too plain to compare sizes; that was checked on real clips.)
    private static func testConvert(_ source: URL) -> Bool {
        var ok = true
        for format in [ExportFormat.h264, .hevc] {
            for q in [0, 65, 100] {
                let dest = ClipTrimmer.outputURL(for: source, label: "\(format.label) q\(q)")
                try? FileManager.default.removeItem(at: dest)
                let sem = DispatchSemaphore(value: 0)
                nonisolated(unsafe) var err: Error?
                Task {
                    do {
                        let d = try await AVURLAsset(url: source).load(.duration)
                        try await ClipConverter.convert(source, range: CMTimeRange(start: .zero, duration: d), format: format,
                                                        quality: q, to: dest) { _ in }
                    } catch { err = error }
                    sem.signal()
                }
                sem.wait()
                if let err { print("FAIL convert \(format.label) q\(q): \(err)"); ok = false; continue }
                print("convert \(format.label) q\(q) (\(ClipConverter.word(for: q, format))) → ", terminator: "")
                if !inspect(dest, audioTracks: 3) { ok = false }
                try? FileManager.default.removeItem(at: dest)
            }
        }

        // 4K: every pixel repeated, brightness and color, and the clip's sound kept.
        func buffer(_ w: Int, _ h: Int, _ fill: (Int, Int, Int) -> UInt8) -> CVPixelBuffer {
            var b: CVPixelBuffer?
            CVPixelBufferCreate(nil, w, h, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, nil, &b)
            CVPixelBufferLockBaseAddress(b!, [])
            for p in 0...1 { for y in 0..<(h >> p) { for x in 0..<w { CVPixelBufferGetBaseAddressOfPlane(b!, p)!.storeBytes(of: fill(p, x, y), toByteOffset: y * CVPixelBufferGetBytesPerRowOfPlane(b!, p) + x, as: UInt8.self) } } }
            CVPixelBufferUnlockBaseAddress(b!, [])
            return b!
        }
        let large = Enlarger(CGSize(width: 24, height: 12)).enlarge(buffer(8, 4) { p, x, y in UInt8(p * 100 + y * 16 + x) })!
        CVPixelBufferLockBaseAddress(large, .readOnly)
        for p in 0...1 { for y in 0..<(12 >> p) { for x in 0..<24 {
            let got = CVPixelBufferGetBaseAddressOfPlane(large, p)!.load(fromByteOffset: y * CVPixelBufferGetBytesPerRowOfPlane(large, p) + x, as: UInt8.self)
            let from = p == 0 ? x / 3 : x / 6 * 2 + x % 2
            if got != UInt8(p * 100 + y / 3 * 16 + from) { print("FAIL 4K: plane \(p) at \(x),\(y) is \(got)"); ok = false }
        } } }
        CVPixelBufferUnlockBaseAddress(large, .readOnly)
        let dest = ClipTrimmer.outputURL(for: source, label: "4K")
        let size: CGSize? = wait {
            do {
                try await ClipConverter.convert(source, range: CMTimeRange(start: .zero, duration: CMTime(value: 1, timescale: 1)), format: .uhd, quality: 100, to: dest) { _ in }
                return try await AVURLAsset(url: dest).loadTracks(withMediaType: .video).first?.load(.naturalSize)
            } catch { print("FAIL 4K: \(error)"); return nil }
        }
        if size.map({ min($0.width, $0.height) }) != 2160 || !inspect(dest, audioTracks: 3) { print("FAIL 4K: \(size ?? .zero)"); ok = false }
        try? FileManager.default.removeItem(at: dest)
        if (try? ClipConverter.uhdSize(CGSize(width: 3440, height: 1440))) != CGSize(width: 5160, height: 2160) || (try? ClipConverter.uhdSize(CGSize(width: 3840, height: 2160))) != nil { print("FAIL 4K: sizes"); ok = false }
        if [0, 100].map({ ClipConverter.uhdBitrate(50_000_000, quality: $0) }) != [6_000_000, 50_000_000] || ClipConverter.uhdBitrate(900_000_000, quality: 100) != 200_000_000 { print("FAIL 4K: bitrates"); ok = false }
        return ok
    }

    /// Copy's fit-to-size: the size steps for a low bitrate, a shrunk copy under a limit, and the scale-down.
    private static func testShare(_ source: URL) -> Bool {
        var ok = true
        let stepped = ClipConverter.outputSize(CGSize(width: 2560, height: 1600), bitrate: 2_000_000, fps: 60)
        if stepped != CGSize(width: 1152, height: 720) { print("FAIL share: 2560×1600 at 2 Mbps → \(stepped), expected 1152×720"); ok = false }
        let sem = DispatchSemaphore(value: 0)
        nonisolated(unsafe) var result: Result<(URL, Int64, CGSize), Error> = .failure(AppError("didn't run"))
        Task {
            do {
                let asset = AVURLAsset(url: source)
                let seconds = try await asset.load(.duration).seconds
                var audio = 0.0
                for t in try await asset.loadTracks(withMediaType: .audio) { audio += Double(try await t.load(.estimatedDataRate)) }
                // A limit that leaves about 100 kbps for video: low enough to force a scale-down.
                let limit = Int64((max(audio, 0) + 160_000) * seconds / 8 / 0.92)
                let out = try await ClipSharer.fit(source, limit: limit) { _ in }
                let size = try await AVURLAsset(url: out).loadTracks(withMediaType: .video).first!.load(.naturalSize)
                result = .success((out, limit, size))
            } catch { result = .failure(error) }
            sem.signal()
        }
        sem.wait()
        switch result {
        case .failure(let e): print("FAIL share fit: \(e)"); ok = false
        case .success(let (out, limit, size)):
            let bytes = ClipSharer.fileSize(out)
            print("share fit → \(bytes) bytes (limit \(limit)), \(Int(size.width))×\(Int(size.height)): ", terminator: "")
            if bytes > limit { print("FAIL over the limit"); ok = false }
            else if !inspect(out, audioTracks: 1) { ok = false }
            try? FileManager.default.removeItem(at: out)
        }
        return ok
    }

    /// Free up space: an old clip is listed, then shrunk to HEVC in place (same name, its sound tracks and game
    /// kept, the original "in the Trash"), and not listed again.
    private static func testShrink(_ source: URL) -> Bool {
        let fm = FileManager.default
        let d = source.deletingLastPathComponent().appendingPathComponent("shrink-test")
        try? fm.removeItem(at: d)
        try? fm.createDirectory(at: d.appendingPathComponent("trash"), withIntermediateDirectories: true)
        let url = d.appendingPathComponent("Replay 2026-01-01 at 10.00.00.mp4")
        try? fm.copyItem(at: source, to: url)
        ClipTags.set(url, .game, "Minecraft")
        let old = Date().addingTimeInterval(-30 * 86_400)
        try? fm.setAttributes([.creationDate: old, .modificationDate: old], ofItemAtPath: url.path)
        let before = ClipStorage.scan(d, prefixes: [], busy: nil)
        let trash = d.appendingPathComponent("trash")
        let result: Result<Int64, Error> = wait {
            do {
                // The synthetic clip barely shrinks, so any new file counts here: this checks the swap.
                return .success(try await ClipStorage.shrinkOne(url, worthIt: 100) { u in
                    let to = trash.appendingPathComponent(u.lastPathComponent)
                    try FileManager.default.moveItem(at: u, to: to)
                    return to
                })
            } catch { return .failure(error) }
        }
        let after = ClipStorage.scan(d, prefixes: [], busy: nil)
        defer { try? fm.removeItem(at: d) }
        switch result {
        case .failure(let e): print("FAIL shrink: \(e)"); return false
        case .success(var saved):
            saved = max(saved, fm.fileExists(atPath: trash.appendingPathComponent(url.lastPathComponent).path) ? 1 : 0)
            let codec = wait { () -> String in
                let t = try? await AVURLAsset(url: url).loadTracks(withMediaType: .video).first
                let f = try? await t?.load(.formatDescriptions).first
                return f.map { ClipLibrary.codecName(CMFormatDescriptionGetMediaSubType($0)) } ?? "?"
            }
            print("shrink: \(before.candidates.count) candidate, saved \(saved / 1024) KB, now \(codec), " +
                  "original kept in trash: \(fm.fileExists(atPath: trash.appendingPathComponent(url.lastPathComponent).path)), " +
                  "candidates after: \(after.candidates.count) → ", terminator: "")
            // A clip that wouldn't get much smaller is left as it is (and not offered again); either way it's not listed again.
            var ok = before.candidates.count == 1 && after.candidates.isEmpty && fm.fileExists(atPath: url.path)
            if saved > 0 {
                ok = ok && codec == "HEVC" && ClipTags.get(url, .game) == "Minecraft"
                    && fm.fileExists(atPath: trash.appendingPathComponent(url.lastPathComponent).path)
                ok = inspect(url, audioTracks: 3) && checkNames(url, ["All sound + Mic", "Mic", "Discord"]) && ok
            } else { print("kept as it was") }
            if !ok { print("FAIL shrink") }
            return ok
        }
    }

    /// Cutting 1.2s–3.7s out of the 5s recording should give a 2.5s clip, without re-encoding.
    private static func testTrim(_ source: URL) -> Bool {
        let dest = ClipTrimmer.outputURL(for: source)
        try? FileManager.default.removeItem(at: dest)
        let range = CMTimeRange(start: CMTime(seconds: 1.2, preferredTimescale: 600),
                                end: CMTime(seconds: 3.7, preferredTimescale: 600))
        let sem = DispatchSemaphore(value: 0)
        nonisolated(unsafe) var trimError: Error?
        nonisolated(unsafe) var length = 0.0
        Task {
            do {
                try await ClipTrimmer.trim(source, range: range, to: dest)
                length = try await AVURLAsset(url: dest).load(.duration).seconds
            } catch { trimError = error }
            sem.signal()
        }
        sem.wait()
        if let trimError { print("FAIL trim: \(trimError)"); return false }
        print(String(format: "trimmed to %.2fs (wanted 2.50s) → ", length), terminator: "")
        var ok = inspect(dest, audioTracks: 3) && checkNames(dest, ["All sound + Mic", "Mic", "Discord"])
        if abs(length - 2.5) > 0.1 { print("FAIL trim length"); ok = false }
        try? FileManager.default.removeItem(at: dest)
        return ok
    }

    /// 480 samples of sound from sample `start` on, with a click at half past every second.
    private static func clicks(_ format: AVAudioFormat, start: Int, base: CMTime) -> CMSampleBuffer? {
        let rate = Int(format.sampleRate)
        let sample = makeAudio(fmt: format.formatDescription, frames: 480, startFrame: 0, pts: base + CMTime(value: Int64(start), timescale: Int32(rate)), hz: 0)
        try? sample?.withAudioBufferList { list, _ in
            for buffer in list {
                guard let p = buffer.mData?.assumingMemoryBound(to: Float.self) else { continue }
                for i in 0..<480 {
                    let t = (start + i) % rate - rate / 2
                    p[i] = 0..<(rate / 100) ~= t ? 0.8 * sinf(Float(t) * 2 * .pi * 2000 / Float(rate)) : 0
                }
            }
        }
        return sample
    }

    /// How far each sound track's clicks are from half past the second, at most (1 when there are too few).
    private static func clicksOff(_ url: URL, from start: Double, atLeast: Int) -> [Double] {
        wait {
            var worst: [Double] = []
            let asset = AVURLAsset(url: url)
            for track in (try? await asset.loadTracks(withMediaType: .audio)) ?? [] {
                guard let reader = try? AVAssetReader(asset: asset) else { continue }
                let out = AVAssetReaderTrackOutput(track: track, outputSettings: [
                    AVFormatIDKey: kAudioFormatLinearPCM, AVLinearPCMBitDepthKey: 32, AVLinearPCMIsFloatKey: true,
                    AVLinearPCMIsNonInterleaved: false, AVNumberOfChannelsKey: 1, AVSampleRateKey: 48_000])
                reader.add(out)
                reader.startReading()
                var last = -1.0, off = 0.0, clicks = 0
                while let b = out.copyNextSampleBuffer() {
                    guard let data = try? b.dataBuffer?.dataBytes() else { continue }
                    data.withUnsafeBytes { raw in
                        for (i, v) in raw.bindMemory(to: Float.self).enumerated() where abs(v) > 0.3 {
                            let t = start + b.presentationTimeStamp.seconds + Double(i) / 48_000
                            if t - last > 0.5 { clicks += 1; off = max(off, abs(t - t.rounded(.down) - 0.5)) }
                            last = t
                        }
                    }
                }
                worst.append(clicks >= atLeast ? off : 1)
            }
            return worst
        }
    }

    /// Long replays: footage goes to the drive only while a game is in front, comes back complete and in time, and
    /// the space limit, a drive that can't be written and clearing during a save all hold.
    private static func testLongReplay(dir: URL, codec: VideoCodec) -> Bool {
        let folder = dir.appendingPathComponent("selftest-long"), url = dir.appendingPathComponent("selftest-long.mp4")
        let fm = FileManager.default
        for u in [folder, url] { try? fm.removeItem(at: u) }
        let base = CMTime(value: 1000, timescale: 1), t0 = 1000.0, fps = 30, seconds = 70
        // Everything's encoded once and played into each buffer below.
        nonisolated(unsafe) var frames: [EncodedFrame] = []
        do {
            let encoder = try VideoEncoder(width: 640, height: 360, fps: fps, codec: codec, bitrate: 2_000_000) { frames.append(EncodedFrame($0)) }
            for i in 0..<(fps * seconds) {
                var pb: CVPixelBuffer?
                CVPixelBufferPoolCreatePixelBuffer(nil, encoder.pixelBufferPool!, &pb)
                guard let pb else { continue }
                fill(pb, luma: UInt8(40 + i % 150))
                encoder.encode(pb, pts: base + CMTime(value: Int64(i), timescale: Int32(fps)))
            }
            encoder.flush()
        } catch { print("FAIL long replay: \(error)"); return false }
        let format = AVAudioFormat(standardFormatWithSampleRate: 48_000, channels: 2)!, compressor = SoundCompressor()
        let sound = stride(from: 0, to: seconds * 48_000, by: 480).flatMap { clicks(format, start: $0, base: base).map(compressor.compress) ?? [] }
        func play(_ replay: ReplayBuffer, from: Double = 0, to: Double = 70) {
            var i = sound.firstIndex { $0.presentationTimeStamp.seconds >= t0 + from } ?? sound.count
            for f in frames where f.pts.seconds >= t0 + from && f.pts.seconds < t0 + to {
                while i < sound.count, sound[i].presentationTimeStamp <= f.pts { replay.appendAudio(sound[i], track: .system); i += 1 }
                replay.append(f)
            }
            replay.waitForDrive()
        }
        func buffer(limit: Int64 = .max, folder: URL = folder, game: Bool = true) -> ReplayBuffer {
            let r = ReplayBuffer()
            r.duration = 5
            r.long = LongReplay(limit: limit, reserve: 0, folder: folder)
            if game { r.setInGame("Roblox", at: t0) }
            return r
        }
        func files() -> [URL] { (try? fm.contentsOfDirectory(at: folder, includingPropertiesForKeys: nil)) ?? [] }
        func save(_ snap: ReplaySnapshot) -> Bool {
            try? fm.removeItem(at: url)
            let done = DispatchSemaphore(value: 0)
            nonisolated(unsafe) var saved = false
            ClipWriter.write(snap, to: url) { r in
                if case .success = r { saved = true } else { print("FAIL long replay: \(r)") }
                done.signal()
            }
            done.wait()
            return saved
        }
        /// The clip's frames as they were encoded, in order, each ending in 1 for a keyframe.
        func pictures() -> [Data] {
            wait {
                let asset = AVURLAsset(url: url)
                guard let track = try? await asset.loadTracks(withMediaType: .video).first, let reader = try? AVAssetReader(asset: asset) else { return [] }
                let out = AVAssetReaderTrackOutput(track: track, outputSettings: nil)
                reader.add(out)
                reader.startReading()
                var all: [Data] = []
                while let b = out.copyNextSampleBuffer() { if let d = try? b.dataBuffer?.dataBytes() { all.append(d + [EncodedFrame(b).isKey ? 1 : 0]) } }
                return all
            }
        }
        var ok = true
        func check(_ good: Bool, _ what: String) { if !good { print("FAIL long replay: " + what); ok = false } }

        // All of it a game: 5 to 15 s in memory, the rest on the drive, and one clip across both.
        let whole = buffer()
        play(whole)
        check(files().count == 6 && whole.bytes < frames.reduce(0) { $0 + $1.size } / 4, "\(files().count) files, \(whole.bytes) bytes in memory")
        check(files().allSatisfy { ((try? fm.attributesOfItem(atPath: $0.path))?[.posixPermissions] as? Int) == 0o600 }, "others can read it")
        check(abs(whole.bufferedSeconds - 5) < 0.1 && whole.stretches().count == 1, "buffered \(whole.bufferedSeconds) s")
        check(save(whole.snapshot(seconds: .infinity)) && pictures() == frames.map { ((try? $0.sample.dataBuffer?.dataBytes()) ?? Data()) + [$0.isKey ? 1 : 0] }, "frames are missing or changed")
        let off = clicksOff(url, from: 0, atLeast: 69)
        check(off.count == 1 && off[0] < 0.005 && marksWarmUp(url, tracks: 1), "sound off by \(off)")
        // Partway into a chunk, exactly where one starts, and in memory only.
        for length in [42.5, 40, 5] {
            let snap = whole.snapshot(seconds: length)
            check(save(snap) && 0..<1.1 ~= snap.seconds - length && pictures().count == Int((snap.seconds * Double(fps)).rounded()) + 1, "\(length) s came out as \(snap.seconds) s")
            let off = clicksOff(url, from: snap.start.seconds - t0, atLeast: Int(length) - 1)
            check(off.count == 1 && off[0] < 0.005, "\(length) s: sound off by \(off)")
        }
        // Cleared (or over the limit) while a clip is being saved: the clip still has everything, then the files go.
        do {
            let snap = whole.snapshot(seconds: .infinity)
            whole.clear()
            whole.waitForDrive()
            check(!files().isEmpty && save(snap) && pictures().count == frames.count, "clearing broke a save")
        }
        check(files().isEmpty, "\(files().count) files left after clearing")

        // Another app in front from 20 to 45 s: that never reaches the drive, and no clip runs across it.
        let split = buffer()
        play(split, to: 20)
        split.setInGame(nil, at: t0 + 20)
        play(split, from: 20, to: 45)
        split.setInGame("Minecraft", at: t0 + 45)
        play(split, from: 45)
        var parts = split.stretches()
        check(parts.count == 2 && parts[1].start == t0 && parts[1].game == "Roblox" && 15...17 ~= parts[1].end - t0 && 45...46 ~= parts[0].start - t0, "parts \(parts)")
        if parts.count == 2 {
            let snap = split.snapshot(of: parts[1])
            check(save(snap) && pictures().count == frames.filter { $0.pts.seconds < parts[1].end }.count, "the earlier part didn't save")
            check(split.snapshot(seconds: .infinity).start.seconds == parts[0].start, "a clip ran across a gap")
        }
        // Bookmarks: only while all of it is kept, and never lost to the space limit or to leaving the game right after.
        do {
            let r = buffer()
            nonisolated(unsafe) var left: [ReplayBuffer.Bookmarked] = []
            r.onBookmarkLeaving = { left.append($0) }
            play(r, to: 12)
            guard let b = r.bookmark() else { check(false, "couldn't bookmark"); return false }
            r.setInGame(nil, at: t0 + 12.5)
            check(r.bookmark() == nil, "bookmarked something that isn't kept")
            play(r, from: 12, to: 40)
            r.setInGame("Roblox", at: t0 + 40)
            play(r, from: 40, to: 42)
            check(r.bookmark() == nil, "bookmarked across a gap")
            let taken = r.takeBookmarks()
            check(taken.count == 1 && taken[0].game == "Roblox" && !r.hasBookmarks, "\(taken.count) bookmarks")
            if let s = taken.first?.footage {
                check(abs(s.start.seconds - b.start) < 0.01 && b.end - s.end.seconds < 1.1 && save(s) && pictures().count == Int((s.seconds * Double(fps)).rounded()) + (s.end.seconds < b.end ? 0 : 1), "a bookmark came out as \(s.start.seconds - t0) to \(s.end.seconds - t0)")
                let off = clicksOff(url, from: s.start.seconds - t0, atLeast: 3)
                check(off.count == 1 && off[0] < 0.005, "bookmark: sound off by \(off)")
            }
            r.clear()
            let small = buffer(limit: Int64(frames.reduce(0) { $0 + $1.size } / 4))
            small.onBookmarkLeaving = { left.append($0) }
            play(small, to: 12)
            let early = small.bookmark()
            for t in stride(from: 12.0, to: 70, by: 5) { play(small, from: t, to: min(t + 5, 70)) }
            check(left.count == 1 && !small.hasBookmarks && left[0].footage.start.seconds == early?.start && left[0].footage.end.seconds == early?.end && save(left[0].footage)
                  && pictures().count == Int((left[0].footage.seconds * Double(fps)).rounded()) + 1, "the space limit took a bookmark: \(left.map(\.footage.seconds))")
            left = []
            small.clear()
        }
        // Capture restarts: what there is stays, as a part of its own.
        split.interrupt()
        split.waitForDrive()
        parts = split.stretches()
        check(parts.count == 2 && !parts[0].isCurrent && parts[0].end == t0 + Double(fps * seconds - 1) / Double(fps) && split.bufferedSeconds == 0, "after a restart \(parts)")
        check(save(split.snapshot(of: parts[0])), "the part before a restart didn't save")
        split.long = nil
        split.waitForDrive()
        check(files().isEmpty, "turning it off left \(files().count) files")

        // No game at all: nothing on the drive, and the replay works as it always did.
        let plain = buffer(game: false)
        play(plain)
        check(files().isEmpty && abs(plain.bufferedSeconds - 5) < 0.1 && plain.snapshot(seconds: .infinity).seconds < 6.1, "without a game")

        let limited = buffer(limit: 6_000_000)
        play(limited)
        let size = files().reduce(0) { $0 + ((try? $1.resourceValues(forKeys: [.fileSizeKey]).fileSize) ?? 0) }
        check(!files().isEmpty && size < 6_100_000 && save(limited.snapshot(seconds: .infinity)), "\(size) bytes with a 6 MB limit")
        limited.clear()

        // A folder that can't be made: one notice, and the replay goes on from memory.
        let broken = buffer(folder: url.appendingPathComponent("no"))
        nonisolated(unsafe) var notices = 0
        broken.onDriveProblem = { _ in notices += 1 }
        for t in stride(from: 0.0, to: 70, by: 10) { play(broken, from: t, to: t + 10) } // time for the drive to answer, as in real use
        check(notices == 1 && abs(broken.bufferedSeconds - 5) < 0.1 && broken.snapshot(seconds: .infinity).seconds < 6.1 && save(broken.snapshot()), "\(notices) notices, \(broken.snapshot(seconds: .infinity).seconds) s with a broken drive")
        limited.waitForDrive()
        try? fm.removeItem(at: folder)
        print("long replays, \(codec.short): " + (ok ? "ok" : "FAIL"))
        return ok
    }

    /// Sound compressed as it arrives stays in time with the picture, in a clip that starts partway through, with
    /// a microphone that changes format on the way and an app at another rate that goes quiet for a moment. There's a click at half past every second.
    private static func testSoundTiming(dir: URL) -> Bool {
        let url = dir.appendingPathComponent("selftest-timing.mp4")
        try? FileManager.default.removeItem(at: url)
        let replay = ReplayBuffer()
        replay.duration = 3
        let base = CMTime(value: 1000, timescale: 1)
        func feed(_ track: AudioTrack, rate: Int, channels: UInt32, from: Double, to: Double, _ compressor: SoundCompressor) {
            let format = AVAudioFormat(standardFormatWithSampleRate: Double(rate), channels: channels)!
            for start in stride(from: Int(from * Double(rate)), to: Int(to * Double(rate)), by: 480) {
                guard let sample = clicks(format, start: start, base: base) else { print("FAIL sound timing: no sample"); return }
                for s in compressor.compress(sample) { replay.appendAudio(s, track: track) }
            }
        }
        feed(.system, rate: 48_000, channels: 2, from: 0, to: 6, SoundCompressor())
        let mic = SoundCompressor()
        feed(.mic, rate: 48_000, channels: 1, from: 0, to: 4, mic)
        feed(.mic, rate: 44_100, channels: 2, from: 4, to: 6, mic)
        do {
            let format = AVAudioFormat(standardFormatWithSampleRate: 44_100, channels: 2)!
            let app = try AACTrackEncoder(input: format, rate: 48_000)
            for start in stride(from: 0, to: 6 * 44_100, by: 480) where !(4.6..<5.0 ~= Double(start) / 44_100) {
                guard let sample = clicks(format, start: start, base: base), let pcm = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 480) else { continue }
                pcm.frameLength = 480
                CMSampleBufferCopyPCMDataIntoAudioBufferList(sample, at: 0, frameCount: 480, into: pcm.mutableAudioBufferList)
                for s in app.encode(pcm, pts: sample.presentationTimeStamp) { replay.appendAudio(s, track: .app("Quiet")) }
            }
            let encoder = try VideoEncoder(width: 640, height: 360, fps: 60, codec: .h264, bitrate: 1_000_000) { replay.append(EncodedFrame($0)) }
            for i in 0..<360 {
                var pb: CVPixelBuffer?
                CVPixelBufferPoolCreatePixelBuffer(nil, encoder.pixelBufferPool!, &pb)
                guard let pb else { continue }
                fill(pb, luma: 80)
                encoder.encode(pb, pts: base + CMTime(value: Int64(i), timescale: 60))
            }
            encoder.flush()
        } catch { print("FAIL sound timing: \(error)"); return false }

        let snapshot = replay.snapshot()
        let start = snapshot.start.seconds - base.seconds
        // Sound from before the clip goes, except for the half second kept on purpose and up to a second more.
        let held = (snapshot.audio[.system]?.first).map { start - ($0.presentationTimeStamp.seconds - base.seconds) } ?? -1
        let done = DispatchSemaphore(value: 0)
        nonisolated(unsafe) var saved = false
        ClipWriter.write(snapshot, to: url) { r in
            if case .success = r { saved = true } else { print("FAIL sound timing: \(r)") }
            done.signal()
        }
        done.wait()
        guard saved else { return false }
        let worst = clicksOff(url, from: start, atLeast: 3)
        print("sound timing: clicks off by at most " + worst.map { String(format: "%.1f ms", $0 * 1000) }.joined(separator: ", ") + String(format: "; %.2f s of sound before the clip", held))
        // After the microphone changes, or an app was quiet, it may be off by up to one packet (21 ms).
        let ok = worst.count == 3 && worst[0] < 0.005 && worst[1] < 0.022 && worst[2] < 0.022 && 0...1.6 ~= held && marksWarmUp(url, tracks: 3)
        if !ok { print("FAIL sound timing") }
        return ok
    }

    /// Every sound track has to say how long AAC's warm-up is ("sgpd" is where). Apple's players know anyway, so
    /// reading the clip back here can't tell, but in others the sound would be 44 ms late.
    private static func marksWarmUp(_ url: URL, tracks: Int) -> Bool {
        guard var rest = try? Data(contentsOf: url)[...] else { return false }
        var found = 0
        while let r = rest.range(of: Data("sgpd".utf8)) { found += 1; rest = rest[r.upperBound...] }
        let ok = found > 0 && found % tracks == 0 // a recording's index is in it twice
        if !ok { print("FAIL \(url.lastPathComponent): \(found) notes on the warm-up for \(tracks) sound tracks") }
        return ok
    }

    /// The log keeps the newest lines and one older file.
    private static func testLog(dir: URL) -> Bool {
        let url = dir.appendingPathComponent("log-test/rewind.log"), old = url.appendingPathExtension("old")
        try? FileManager.default.removeItem(at: url.deletingLastPathComponent())
        for i in 1...5 { Log.write("info", "line \(i)", to: url, limit: 80) } // about 34 bytes each: full after three
        let now = (try? String(contentsOf: url, encoding: .utf8)) ?? "", before = (try? String(contentsOf: old, encoding: .utf8)) ?? ""
        print("log: \(now.split(separator: "\n").last ?? "")")
        let ok = now.hasSuffix(" [info] line 5\n") && now.split(separator: "\n").count == 2 && before.split(separator: "\n").count == 3
        if !ok { print("FAIL log") }
        return ok
    }

    /// What's new after an update: every version since the last one, without the other system's lines or what isn't out yet.
    private static func testWhatsNew() -> Bool {
        let log = "# Changelog\n\n## Unreleased\n\n- soon\n\n## 2.10.0 (2026-02-02)\r\n\r\n- **Both**\r\n- Mac: a log\r\n- Windows: a fix\n\n"
            + "## 2.9.0 (2026-01-02)\n\n- Windows: only there\n\n## 2.8.0 (2026-01-01)\n\n- Older\n"
        func shown(_ seen: String?, _ current: String) -> String {
            WhatsNew.notes(in: log, after: seen, upTo: current, skip: "Windows: ", strip: "Mac: ")
                .map { "\($0.version): " + $0.lines.joined(separator: ", ") }.joined(separator: "; ")
        }
        let got = [shown("2.7.0", "2.10.0"), shown(nil, "2.10.0"), shown("2.10.0", "2.10.0"), shown("2.8.0", "2.9.0"), shown("2.11.0", "2.10.0")]
        let ok = got == ["2.10.0: **Both**, A log; 2.8.0: Older", "2.10.0: **Both**, A log", "", "", ""]
        print("\(ok ? "" : "FAIL ")what's new: \(got)")
        return ok
    }

    /// Trim's handles stay in the clip and never cross, and the player's clock counts like a clock.
    private static func testTrimHandles() -> Bool {
        let moved = { (start: Bool, t: Double) in ClipPreview.moved(2...8, start: start, to: t, length: 10) }
        let short = ClipPreview.moved(0...1, start: true, to: 5, length: 1)
        let ok = moved(true, 3) == 3...8 && moved(true, -1) == 0...8 && moved(true, 9) == 7.8...8 && moved(false, 1) == 2...2.2 && moved(false, 99) == 2...10
            && short == 0.9...1 && [0, 59.9, 60, 3723, .nan].map(clockText) == ["0:00", "0:59", "1:00", "1:02:03", "0:00"]
        print("\(ok ? "" : "FAIL ")trim handles")
        return ok
    }

    /// No two actions start with the same shortcut, and the newer ones give way to a key that's already used. (The Windows self-test has the same one.)
    private static func testHotkeys() -> Bool {
        let keys = HotkeyAction.allCases.map { $0.hotkey(in: [:]) }
        let distinct = Set(keys.map { [$0.keyCode, $0.modifiers] }).count == keys.count && keys.allSatisfy(\.isSet)
        let mine = HotkeyAction.gallery.defaultHotkey, saved = [HotkeyAction.saveReplay.rawValue: mine]
        let ok = distinct && !HotkeyAction.gallery.hotkey(in: saved).isSet && HotkeyAction.settings.hotkey(in: saved).isSet && HotkeyAction.saveReplay.hotkey(in: saved) == mine
            && HotkeyAction.gallery.hotkey(in: [HotkeyAction.gallery.rawValue: mine]) == mine
        print("\(ok ? "" : "FAIL ")shortcuts: \(keys.map(\.display).joined(separator: " "))")
        return ok
    }

    /// Only someone who never had the app gets the welcome screen, and what OBS writes is read right. (The Windows self-test has the same ones.)
    private static func testWelcome(dir: URL) -> Bool {
        let missing = dir.appendingPathComponent("not here")
        let first = Settings.isFirstLaunch(notesSeen: nil, folder: nil, log: missing) && !Settings.isFirstLaunch(notesSeen: "2.8.2", folder: nil, log: missing)
            && !Settings.isFirstLaunch(notesSeen: nil, folder: "/x", log: missing) && !Settings.isFirstLaunch(notesSeen: nil, folder: nil, log: dir)

        let simple = Recorder.read("\u{FEFF}[Output]\r\nMode=Simple\r\n[SimpleOutput]\r\nFilePath=\(dir.path)\r\nRecQuality=HQ\r\nRecRB=true\r\nRecEncoder=apple_hevc\r\n[Video]\r\nFPSCommon=59.94\r\nBaseCY=1117\r\nOutputCY=1117\r\n"
            + "[Hotkeys]\r\nReplayBuffer={\"ReplayBuffer.Save\":[{\"key\":\"OBS_KEY_F9\"}]}\r\nOBSBasic.StartRecording={\"bindings\":[{\"command\":true,\"shift\":true,\"key\":\"OBS_KEY_K\"}]}\r\n",
            scenes: #"{"AuxAudioDevice1":{"muted":false,"settings":{"device_id":"default"}}}"#)
        let simpleOK = simple.quality == .veryHigh && simple.mbps == nil && simple.codec == .hevc && simple.replaySeconds == 20 && simple.fps == 60 && simple.resolution == .native && simple.microphone == true
            && simple.folder?.path == dir.path && simple.hotkeys[.saveReplay]?.display == "F9" && simple.hotkeys[.toggleRecording]?.display == "⇧⌘K"
        let advanced = Recorder.read("[Output]\nMode=Advanced\n[AdvOut]\nRecEncoder=com.apple.videotoolbox.videoencoder.ave.avc\nRecRBTime=2\nRecFilePath=/not/here\n[Video]\nFPSType=1\nFPSInt=144\nBaseCY=1440\nOutputCY=900\n"
            + "[Hotkeys]\nReplayBuffer={\"ReplayBuffer.Save\":[{\"key\":\"OBS_KEY_S\"}]}\n", record: #"{"bitrate":50000,"rate_control":"CBR"}"#, scenes: #"{"AuxAudioDevice1":{"muted":true}}"#)
        let advancedOK = advanced.mbps == 50 && advanced.codec == .h264 && advanced.replaySeconds == nil && advanced.fps == 144 && advanced.resolution == nil && advanced.microphone == false
            && advanced.folder == nil && advanced.hotkeys.isEmpty
        let usual = Recorder.read("[General]\nName=Untitled\n") // everything still at OBS's defaults
        let usualOK = usual.mbps == 6 && usual.fps == 30 && usual.replaySeconds == nil && usual.microphone == nil && usual.resolution == nil
        let shared = Recorder.read("[Output]\nMode=Advanced\n[AdvOut]\nEncoder=obs_x264\n", stream: #"{"rate_control":"CRF","crf":23}"#)
        let sharedOK = shared.quality == .high && shared.mbps == nil && shared.codec == .h264

        // Where OBS and Streamlabs keep them, and f0e blur's own settings.
        let support = dir.appendingPathComponent("recorders"), fm = FileManager.default
        try? fm.removeItem(at: support)
        for (path, text) in ["obs-studio/user.ini": "[Basic]\nProfileDir=Mine\nSceneCollectionFile=Games\n", "obs-studio/basic/profiles/Mine/basic.ini": "[Video]\nFPSCommon=120\n",
                             "obs-studio/basic/scenes/Games.json": #"{"AuxAudioDevice1":{}}"#, "slobs-client/basic.ini": "[Video]\nFPSCommon=48\n",
                             "blur.cfg": "[blur v2.45]\nblur: true\nblur amount: 1.6\nblur output fps: 60\ninterpolated fps: 2380\n"] {
            let url = support.appendingPathComponent(path)
            try? fm.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try? Data(text.utf8).write(to: url)
        }
        let found = Recorder.find(in: support)
        let foundOK = found.map(\.fps) == [120, 48] && found.map(\.microphone) == [true, nil] && Recorder.find(in: missing).isEmpty
            && BlurPreset.own(support.appendingPathComponent("blur.cfg"))?["interpolated fps"] == "2380" && BlurPreset.own(missing) == nil
        try? fm.removeItem(at: support)
        let ok = first && simpleOK && advancedOK && usualOK && sharedOK && foundOK
        print("\(ok ? "" : "FAIL ")welcome screen: first launch \(first), OBS \(simpleOK) \(advancedOK) \(usualOK) \(sharedOK), found \(foundOK)")
        return ok
    }

    /// An MKV written here (frames out of order, laced sound, no sizes, cut off at the end) converted. (The Windows self-test has the same one.)
    private static func testMkv(dir: URL) -> Bool {
        func hex(_ s: String) -> [UInt8] { stride(from: 0, to: s.count, by: 2).map { UInt8(s.dropFirst($0).prefix(2), radix: 16)! } }
        func el(_ id: String, _ body: [UInt8]) -> [UInt8] { hex(id) + [0x40, UInt8(body.count)] + body }
        let endless = hex("01FFFFFFFFFFFFFF"), shown = [0, 300, 100, 200, 400, 700, 500, 600] // milliseconds, in the order they're stored
        func picture(_ i: Int) -> [UInt8] { Array(repeating: UInt8(i + 1), count: 20 + i) }
        func sound(_ i: Int) -> [UInt8] { Array(repeating: UInt8(0x40 + i), count: 10 + i) }
        let video = el("AE", el("D7", [1]) + el("83", [1]) + el("86", Array("V_MPEG4/ISO/AVC".utf8)) + el("63A2", hex("0164001FFFE100046764001F01000268EE")) + el("E0", el("B0", [2, 128]) + el("BA", [1, 104])))
        let audio = el("AE", el("D7", [2]) + el("83", [2]) + el("86", Array("A_AAC".utf8)) + el("536E", Array("Mic".utf8)) + el("63A2", hex("1190")) + el("E1", el("B5", hex("473B8000")) + el("9F", [2])))
        var file = el("1A45DFA3", el("4282", Array("matroska".utf8))) + hex("18538067") + endless + el("1654AE6B", video + audio) + hex("1F43B675") + endless + el("E7", [0])
        for (i, t) in shown.enumerated() { file += el("A3", [0x81, UInt8(t >> 8), UInt8(t & 255), i % 4 == 0 ? 0x80 : 0] + picture(i)) }
        file += el("A3", [0x82, 0, 0, 0x82, 1, 10] + sound(0) + sound(1)) // the three kinds of lacing
        file += el("A3", [0x82, 0, 43, 0x86, 1, 0x80 | 12] + sound(2) + sound(3))
        file += el("A3", [0x82, 0, 85, 0x84, 1] + sound(4) + sound(4))
        file += el("A3", Array(repeating: 0, count: 50)).prefix(20)
        let mkv = dir.appendingPathComponent("selftest.mkv"), mp4 = dir.appendingPathComponent("selftest-mkv.mp4")
        try? FileManager.default.removeItem(at: mp4)
        defer { for f in [mkv, mp4] { try? FileManager.default.removeItem(at: f) } }
        let sem = DispatchSemaphore(value: 0)
        nonisolated(unsafe) var got: [String] = [], refused = ""
        Task {
            do {
                try Data(file).write(to: mkv)
                let read = try MkvFile(mkv)
                for t in read.tracks { got.append(t.frames.enumerated().allSatisfy { i, f in [UInt8](read.bytes(f, of: t)) == (t.isVideo ? picture(i) : sound(min(i, 4))) && f.key == (!t.isVideo || i % 4 == 0) } ? "\(t.frames.count)" : "wrong") }
                try await MkvConverter.convert(mkv, to: mp4)
                let asset = AVURLAsset(url: mp4)
                for type in [AVMediaType.video, .audio] {
                    guard let track = try await asset.loadTracks(withMediaType: type).first else { got.append("no \(type.rawValue)"); continue }
                    let reader = try AVAssetReader(asset: asset), output = AVAssetReaderTrackOutput(track: track, outputSettings: nil)
                    reader.add(output); reader.startReading()
                    var times: [Int] = [], bytes = 0
                    while let s = output.copyNextSampleBuffer() {
                        guard s.numSamples > 0 else { continue }
                        times.append(Int((s.presentationTimeStamp.seconds * 1000).rounded())); bytes += s.totalSampleSize
                    }
                    got.append(type == .video ? "\(times) \(bytes)" : "\(times.first ?? -1) \(bytes)")
                }
                got.append(String(format: "%.2f", try await asset.load(.duration).seconds))
                try Data(count: 100).write(to: mkv)
                try await MkvConverter.convert(mkv, to: mp4)
            } catch { refused = error.localizedDescription }
            sem.signal()
        }
        sem.wait()
        // Raw frames come with the file's own times: 100 ms later than they're shown, so that none is shown before it's decoded.
        let times = MkvConverter.decodeTimes(shown.map(Int64.init))
        let ok = got == ["8", "6", "\(shown.map { $0 + 100 }) 188", "0 74", "0.80"] && refused == "This isn't an MKV file." && times == times.sorted() && zip(times, shown).allSatisfy { $0 <= $1 }
            && MkvConverter.output(for: mkv, in: dir).lastPathComponent == "selftest.mp4"
        print("\(ok ? "" : "FAIL ")MKV to MP4: \(got) \(refused)")
        return ok
    }

    /// The menu bar icon: hollow when idle, solid with Instant Replay on, only its right half red while recording.
    private static func testMenuBarIcon() -> Bool {
        func look(recording: Bool, replay: Bool) -> String {
            let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 64, pixelsHigh: 64, bitsPerSample: 8, samplesPerPixel: 4,
                                       hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
            NSGraphicsContext.saveGraphicsState()
            NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
            AppDelegate.menuBarIcon(recording: recording, replay: replay).draw(in: NSRect(x: 0, y: 0, width: 64, height: 64))
            NSGraphicsContext.restoreGraphicsState()
            return [14, 50].map { x in
                let c = rep.colorAt(x: x, y: 32)!
                return c.alphaComponent < 0.1 ? "empty" : c.redComponent - c.greenComponent > 0.4 ? "red" : "solid"
            }.joined(separator: "+")
        }
        let got = [look(recording: false, replay: false), look(recording: false, replay: true), look(recording: true, replay: true)]
        let ok = got == ["empty+empty", "solid+solid", "solid+red"]
        print("\(ok ? "" : "FAIL ")menu bar icon: \(got)")
        return ok
    }

    /// Game grouping: clips tagged with a game (or named after an app) are listed under it, the rest under Other.
    private static func testGames(dir: URL) -> Bool {
        let fm = FileManager.default
        let d = dir.appendingPathComponent("games-test")
        try? fm.removeItem(at: d)
        try? fm.createDirectory(at: d, withIntermediateDirectories: true)
        let files: [(String, String?)] = [
            ("Replay 2026-01-03 at 10.00.00.mp4", "Minecraft"),
            ("Roblox 2026-01-02 at 10.00.00.mp4", nil), // named after the app
            ("Replay 2026-01-01 at 10.00.00.mp4", nil),
        ]
        for (i, (name, game)) in files.enumerated() {
            let url = d.appendingPathComponent(name)
            fm.createFile(atPath: url.path, contents: Data([0]))
            try? fm.setAttributes([.creationDate: Date().addingTimeInterval(-Double(i) * 60)], ofItemAtPath: url.path)
            ClipTags.set(url, .game, game)
        }
        let all = ClipLibrary.recent(in: d, excluding: nil, appPrefixes: ["Roblox"])
        let roblox = ClipLibrary.recent(in: d, excluding: nil, appPrefixes: ["Roblox"], game: "Roblox").items.map(\.url.lastPathComponent)
        let other = ClipLibrary.recent(in: d, excluding: nil, appPrefixes: ["Roblox"], game: ClipLibrary.other).items.map(\.url.lastPathComponent)
        print("games: \(all.games) other: \(all.hasOther); Roblox → \(roblox); Other → \(other)")
        try? fm.removeItem(at: d)
        let ok = all.games == ["Minecraft", "Roblox"] && all.hasOther && roblox == [files[1].0] && other == [files[2].0]
        if !ok { print("FAIL games") }
        return ok
    }

    /// Backing up a favourite: copied whole with its notes, once, never over another file, and never into a folder that isn't there.
    private static func testBackup(dir: URL) -> Bool {
        let fm = FileManager.default
        let d = dir.appendingPathComponent("backup-test"), clips = d.appendingPathComponent("clips"), to = d.appendingPathComponent("backup")
        try? fm.removeItem(at: d)
        for f in [clips, to] { try? fm.createDirectory(at: f, withIntermediateDirectories: true) }
        var ok = true
        func check(_ good: Bool, _ what: String) { if !good { print("FAIL backup: " + what); ok = false } }
        func files() -> [String] { ((try? fm.contentsOfDirectory(atPath: to.path)) ?? []).sorted() }
        func read(_ name: String) -> String? { try? String(contentsOf: to.appendingPathComponent(name), encoding: .utf8) }
        let clip = clips.appendingPathComponent("Replay a.mp4"), renamed = clips.appendingPathComponent("clutch.mp4")
        try? Data("mine".utf8).write(to: clip)
        ClipTags.set(clip, .game, "Minecraft")
        try? Data("else".utf8).write(to: to.appendingPathComponent("Replay a.mp4")) // another file with its name, as long
        do {
            try Backup.copy(clip, to: to)
            check(files() == ["Replay a 2.mp4", "Replay a.mp4"] && read("Replay a.mp4") == "else" && read("Replay a 2.mp4") == "mine", "name clash: \(files())")
            check(ClipTags.get(to.appendingPathComponent("Replay a 2.mp4"), .game) == "Minecraft", "notes")
            try fm.moveItem(at: clip, to: renamed)
            try Backup.copy(renamed, to: to)
            check(files().count == 2, "a renamed clip was copied again")
            ClipTags.set(renamed, .backup, nil)
            try fm.moveItem(at: renamed, to: clips.appendingPathComponent("Replay a 2.mp4"))
            try Backup.copy(clips.appendingPathComponent("Replay a 2.mp4"), to: to)
            check(files().count == 2, "the same clip was copied again")
        } catch { check(false, "\(error)") }
        try? Data("new".utf8).write(to: clip)
        let gone = d.appendingPathComponent("unplugged")
        check((try? Backup.copy(clip, to: gone)) == nil && !fm.fileExists(atPath: gone.path), "a missing folder was made")
        check((try? Backup.copy(clip, to: clips)) == nil && ClipTags.get(clip, .backup) == nil, "backed up into the clips folder")
        try? fm.setAttributes([.posixPermissions: 0o500], ofItemAtPath: to.path) // can't be written to
        check((try? Backup.copy(clip, to: to)) == nil && files().count == 2 && ClipTags.get(clip, .backup) == nil, "a failed copy counted")
        try? fm.setAttributes([.posixPermissions: 0o700], ofItemAtPath: to.path)
        try? fm.removeItem(at: d)
        print("backup: " + (ok ? "ok" : "FAIL"))
        return ok
    }

    /// Clips of the same footage are pointed out: saved twice, but not a short clip in a long one, touching or separate
    /// ones, and a trim says what it was made from. (The Windows self-test has the same clips.)
    private static func testTwins(dir: URL) -> Bool {
        let fm = FileManager.default
        let d = dir.appendingPathComponent("twins-test")
        try? fm.removeItem(at: d)
        try? fm.createDirectory(at: d, withIntermediateDirectories: true)
        let clips: [(String, String?)] = [ // name, times in ms
            ("Replay 2026-01-01 at 10.02.00.mp4", "1000000-1120000"),
            ("Replay 2026-01-01 at 10.02.30.mp4", "1030000-1150000"), // 90 of 120 s shared with the first
            ("Replay 2026-01-01 at 10.05.00.mp4", "1150000-1270000"), // starts where the second ends
            ("Recording 2026-01-01 at 09.00.00.mp4", "2000000-5600000"),
            ("Replay 2026-01-01 at 09.10.00.mp4", "2100000-2220000"), // 2 minutes of an hour
            ("Replay 2026-01-01 at 08.00.00.mp4", nil),
            ("Replay 2026-01-01 at 07.00.00.mp4", "bad-note"),
        ]
        func url(_ i: Int) -> URL { d.appendingPathComponent(clips[i].0) }
        for (i, c) in clips.enumerated() { fm.createFile(atPath: url(i).path, contents: Data([0])); ClipTags.set(url(i), .span, c.1) }
        let trim = d.appendingPathComponent("Replay 2026-01-01 at 10.05.00 (trimmed).mp4")
        fm.createFile(atPath: trim.path, contents: Data([0]))
        ClipTags.copy(from: url(2), to: trim, range: 10...110)
        let found = ClipLibrary.recent(in: d, excluding: nil).twins
        let said = Dictionary(uniqueKeysWithValues: found.map { ($0.key.lastPathComponent, $0.value.label) })
        let ok = ClipTags.get(trim, .span) == "1160000-1260000-copy" && said == [
            clips[0].0: "Mostly the same as Replay 10.02.30", clips[1].0: "Mostly the same as Replay 10.02.00",
            trim.lastPathComponent: "Made from Replay 10.05.00"]
        print("same footage: \(said.count) pointed out")
        if !ok { print("FAIL same footage: \(said)") }
        try? fm.removeItem(at: d)
        return ok
    }

    /// A session's highlights follow it into a trim, and a click near the start of one lands on it. (The Windows self-test has the same ones.)
    private static func testMarks(dir: URL) -> Bool {
        let from = dir.appendingPathComponent("selftest-marks.mp4"), to = dir.appendingPathComponent("selftest-marks-trim.mp4")
        for u in [from, to] { FileManager.default.createFile(atPath: u.path, contents: Data([0])) }
        defer { for u in [from, to] { try? FileManager.default.removeItem(at: u) } }
        ClipTags.set(from, .marks, "1000-61000,bad,5-5,90000-150000,200000-260000")
        ClipTags.copy(from: from, to: to, range: 30...100)
        let marks = ClipTags.get(from, .marks).flatMap(ClipMarks.init)
        let ok = ClipTags.get(to, .marks) == "0-31000,60000-70000" && marks?.text == "1000-61000,90000-150000,200000-260000"
            && marks?.part(from: 61, to: 90) == nil && ClipMarks("bad") == nil && marks?.snap(88, within: 3) == 90 && marks?.snap(80, within: 3) == 80
            && marks?.at(62, within: 3) == 0 && marks?.at(75, within: 3) == nil && ClipMarks([0..<120_000, 60_000..<180_000]).at(70, within: 1) == 1
            && ClipMarks.around(90_000..<150_000, length: 200) == 30...200 && ClipMarks.around(5000..<10_000, length: 7200) == 0...40
        print("\(ok ? "" : "FAIL ")highlights: \(marks?.text ?? "none") -> \(ClipTags.get(to, .marks) ?? "none")")
        return ok
    }

    /// Keys, and where they go. (The Windows self-test has the same ones.)
    private static let inputLayouts: [([InputKey], String)] = [
        (InputKey.allCases.filter { InputKey.usual & $0.bit != 0 },
         "q:0,0,1 w:1,0,1 e:2,0,1 r:3,0,1 a:0,1,1 s:1,1,1 d:2,1,1 f:3,1,1 shift:0,2,1 ctrl:1,2,1 space:2,2,2 4x3 mouse"),
        ([.w, .a, .s, .d, .space], "w:1,0,1 a:0,1,1 s:1,1,1 d:2,1,1 space:0,2,3 3x3"),
        ([.tab, .w, .d, .shift, .c, .ctrl], "tab:0,0,1 w:2,0,1 d:3,1,1 shift:0,2,1 c:3,2,1 ctrl:0,3,1 4x4"),
        ([.left, .right], " 0x0 mouse"),
        ([.space], "space:0,0,2 2x1"),
    ]

    /// The queue runs one clip at a time in order, and one that's stopped while it waits never starts.
    /// Bookmarks can be changed and trimmed while clips are being saved, and a clip that's done doesn't take their place.
    private static func testMarksWhileSaving(_ source: URL, dir: URL) -> Bool {
        let folder = dir.appendingPathComponent("selftest-saving"), url = folder.appendingPathComponent("long.mp4")
        try? FileManager.default.removeItem(at: folder)
        defer { try? FileManager.default.removeItem(at: folder) }
        do {
            try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
            try FileManager.default.copyItem(at: source, to: url)
        } catch { print("FAIL bookmarks while saving: \(error)"); return false }
        ClipTags.set(url, .marks, "0-1000,1500-2500")
        let wrong = waitForMain { () -> String? in
            let preview = ClipPreview.shared, item = ClipItem(url: url, date: .now)
            preview.open(item, play: false)
            defer { preview.close() }
            for _ in 0..<300 where preview.length == nil { try? await Task.sleep(for: .milliseconds(10)) }
            guard let length = preview.length else { return "the clip didn't open" }
            let part = CMTimeRange(start: .zero, duration: CMTime(seconds: 1, preferredTimescale: 600))
            preview.run(ClipExport(), on: item, range: part)
            preview.run(ClipExport(), on: item, range: part)
            preview.run(ClipExport(format: .h264), on: item, range: part)
            guard preview.isSavingTrim, !ClipQueue.shared.jobs.isEmpty else { return "nothing is being saved" }
            preview.editMark(1, length: length)
            guard preview.editing?.mark == 1 else { return "a bookmark can't be changed meanwhile" }
            preview.moveMark(start: true, to: 1.2)
            for _ in 0..<3000 where preview.isSavingTrim || !ClipQueue.shared.jobs.isEmpty { try? await Task.sleep(for: .milliseconds(10)) }
            guard preview.item == item, preview.editing?.mark == 1 else { return "a saved clip took its place" }
            preview.endMarkEdit()
            guard ClipTags.get(url, .marks) == "0-1000,1200-2500" else { return "the bookmark is \(ClipTags.get(url, .marks) ?? "gone")" }
            preview.run(ClipExport(format: .h264), on: item, range: part)
            for _ in 0..<3000 where !ClipQueue.shared.jobs.isEmpty { try? await Task.sleep(for: .milliseconds(10)) }
            guard preview.item == item else { return "one from the queue took its place" }
            preview.run(ClipExport(), on: item, range: part)
            preview.editMark(0, length: length)
            preview.trimMark()
            guard preview.isTrimming else { return "a bookmark can't be trimmed meanwhile" }
            for _ in 0..<3000 where preview.isSavingTrim { try? await Task.sleep(for: .milliseconds(10)) }
            let files = (try? FileManager.default.contentsOfDirectory(atPath: folder.path).sorted()) ?? []
            return preview.isTrimming && files.count == 6 ? nil : "saved \(files)"
        }
        print("\(wrong == nil ? "" : "FAIL ")bookmarks while saving: \(wrong ?? "ok")")
        return wrong == nil
    }
    private static func testQueue() -> Bool {
        let said = waitForMain { () -> String in
            let queue = ClipQueue(), clip = { (n: String) in URL(fileURLWithPath: "/tmp/\(n).mp4") }
            var log: [String] = [], ids: [UUID] = []
            for n in ["a", "b", "c", "d"] {
                ids.append(queue.add(clip(n), doing: "Blurring", canStop: n != "d") { progress in
                    if Task.isCancelled { log.append("\(n) never"); return }
                    log.append("\(n) starts")
                    progress(0.42)
                    try? await Task.sleep(for: .milliseconds(150))
                    log.append(Task.isCancelled ? "\(n) stopped" : "\(n) done")
                })
            }
            try? await Task.sleep(for: .milliseconds(60))
            log.append("\(queue.short), \(queue.lines[0]), \(queue.lines[1]), \(queue.uses(clip("d"))) \(queue.uses(clip("e")))")
            queue.stop(ids[1])
            for _ in 0..<100 where queue.isWaiting(ids[2]) { try? await Task.sleep(for: .milliseconds(10)) }
            try? await Task.sleep(for: .milliseconds(30))
            queue.stop(ids[2])
            for _ in 0..<100 where queue.isWaiting(ids[3]) { try? await Task.sleep(for: .milliseconds(10)) }
            queue.stop(ids[3]) // has started, so it runs to its end
            for _ in 0..<100 where !queue.jobs.isEmpty { try? await Task.sleep(for: .milliseconds(10)) }
            return (log + [queue.short]).joined(separator: "; ")
        }
        let ok = said == "a starts; 42% +3, Blurring: a, 42%, Waiting: b, true false; b never; a done; c starts; c stopped; d starts; d done; "
        print("\(ok ? "" : "FAIL ")queue: \(ok ? "ok" : said)")
        return ok
    }

    /// Stopping a blur ends a program that ignores being asked, with what it started, and a stopped conversion leaves no file.
    private static func testStopping(_ source: URL, dir: URL) -> Bool {
        let done = DispatchSemaphore(value: 0), dest = dir.appendingPathComponent("selftest-stopped.mp4"), pidFile = dir.appendingPathComponent("selftest-child")
        try? FileManager.default.removeItem(at: pidFile)
        nonisolated(unsafe) var ended = false, converted = true
        let start = Date()
        let blur = Task.detached {
            do { try await F0eBlur.run(URL(fileURLWithPath: "/bin/sh"), ["-c", "trap '' TERM; sleep 20 & echo $! > '\(pidFile.path)'; wait"], home: dir) } catch { ended = error is CancellationError }
            done.signal()
        }
        while !FileManager.default.fileExists(atPath: pidFile.path), Date().timeIntervalSince(start) < 5 { usleep(20_000) }
        usleep(100_000)
        blur.cancel()
        done.wait()
        let convert = Task.detached {
            do {
                try await ClipConverter.convert(source, range: CMTimeRange(start: .zero, duration: CMTime(value: 3, timescale: 1)), format: .h264, quality: 50, to: dest) { _ in }
            } catch { converted = !(error is CancellationError) }
            done.signal()
        }
        usleep(30_000)
        convert.cancel()
        done.wait()
        let child = (try? String(contentsOf: pidFile, encoding: .utf8)).flatMap { Int32($0.trimmingCharacters(in: .whitespacesAndNewlines)) } ?? 0
        usleep(200_000)
        let left = (try? FileManager.default.contentsOfDirectory(atPath: dir.path))?.filter { $0.hasPrefix(".converting") || $0 == dest.lastPathComponent } ?? ["?"]
        let ok = ended && !converted && child > 0 && kill(child, 0) != 0 && Date().timeIntervalSince(start) < 10 && left.isEmpty
        print("\(ok ? "" : "FAIL ")stopping a blur: \(ok ? "ok" : "ended \(ended), converted \(converted), helper \(child), left \(left)")")
        return ok
    }

    /// f0e blur's settings, frame rates and progress. (The Windows self-test has the same examples.)
    private static func testBlurRules() -> Bool {
        let plain = BlurPreset.usual[0].config(clipFps: 120)
        let (own, left) = BlurPreset.read("[blur v2.45]\n\n- blur\nblur: true\nblur amount: 0.7\nblur output fps: 60\nblur weighting: 1,2,1\ninterpolated fps: 5x\ncustom ffmpeg filters: -y /tmp/a\nrife model: ../a\ntimescale: true\noutput timescale: 0.5\ninterpolation block size: 16\nbrightness: nan\nquality: 30\n", name: "A") ?? (BlurPreset(name: ""), [])
        var fast = own
        for (k, v) in ["input timescale": "2", "interpolated fps": "600", "advanced": "true", "blur weighting": "x\nadvanced: true"] { fast[k] = v }
        let written = own.config(clipFps: 120), faster = fast.config(clipFps: 120)
        let presets = left == ["custom ffmpeg filters", "rife model", "brightness"] && own["brightness"] == "1" && own.speed == 0.5 && fast.speed == 0.25
            && written.contains("blur amount: 0.7\nblur output fps: 60\nblur weighting: 1,2,1\n") && written.contains("\ninterpolated fps: 5x\n")
            && written.contains("\ninterpolation block size: 8\n") && faster.contains("\ninterpolation block size: 16\n") && faster.contains("\ninterpolated fps: 300\n")
            && faster.contains("\nblur weighting: 1,2,1\n") && !written.contains("/tmp/a") && !written.contains("../a")
            && BlurPreset.read("hello: there\nblur: true\n", name: "") == nil
            && F0eBlur.soundFilter(own) == "aresample=48000,atempo=0.5" && F0eBlur.soundFilter(fast) == "aresample=48000,asetrate=24000,aresample=48000,atempo=0.5"
        func listed(_ version: String, _ place: String) -> String? {
            let file = "{\"url\":\"\(place)a\",\"sha256\":\"00\",\"size\":1}"
            return try? BlurRelease.newest(in: Data("{\"blur\":{\"version\":\"\(version)\",\"mac\":[\(file),\(file)],\"windows\":[\(file)]}}".utf8)).version
        }
        let f0e = "https://github.com/f0e/blur/releases/download/"
        let ok = presets && plain.contains("blur amount: 1.6\nblur output fps: 120\nblur weighting: gaussian_sym\n") && plain.contains("\ninterpolated fps: 1200\n") && plain.contains("\ntimescale: false\n")
            && listed("2.46", f0e) == "2.46" && listed("2.44", f0e) == "2.45" && listed("2.46", "https://example.com/") == nil && listed("2.46", f0e + "../") == nil
            && F0eBlur.steadyFps([0, 1 / 60, 2 / 60, 1, 1 + 1 / 60, 1 + 2 / 60]) == 60 && F0eBlur.steadyFps([]) == 60
            && F0eBlur.fraction("1.0% complete (1/60)\n28.3% complete (17/60, 0.31 fps)\n") == 28.3 / 100 && F0eBlur.fraction("Finished") == nil
        print("\(ok ? "" : "FAIL ")f0e blur's rules: \(ok ? "ok" : "wrong")")
        return ok
    }

    /// Turning Instant Replay off says why the whole session wasn't kept. (The Windows self-test has the same examples.)
    private static func testSessionNote() -> Bool {
        let note = Controller.sessionNote
        let ok = note(0, false, false, false) == nil
            && note(0, false, false, true)?.contains("turn on Long replays") == true
            && note(60, true, false, true)?.hasPrefix("Saving the last 1:00. The rest wasn't kept") == true
            && note(0, true, false, true)?.hasPrefix("The rest wasn't kept") == true
            && note(600, true, true, true) == "Saving the 10:00 it recorded. You can keep playing."
            && note(20, true, false, false) == "Saving the 20s it recorded. You can keep playing."
        print("\(ok ? "" : "FAIL ")what turning Instant Replay off says: \(ok ? "ok" : "wrong")")
        return ok
    }

    /// A renamed clip is still listed as an Afterimage replay of its game, shows its new name, and cleanup keeps it.
    private static func testRename(dir: URL) -> Bool {
        let fm = FileManager.default
        let d = dir.appendingPathComponent("rename-test")
        try? fm.removeItem(at: d)
        try? fm.createDirectory(at: d, withIntermediateDirectories: true)
        let url = d.appendingPathComponent("Replay 2026-01-01 at 10.00.00.mp4")
        fm.createFile(atPath: url.path, contents: Data([0]))
        ClipTags.set(url, .game, "Minecraft")
        let renamed = MainActor.assumeIsolated {
            ClipLibrary.shared.rename(ClipItem(url: url, date: Date()), to: "insane: clutch")
        }
        let listed = ClipLibrary.recent(in: d, excluding: nil).items.first
        let removed = Cleanup.run(in: d, olderThan: 0, now: Date().addingTimeInterval(86_400 * 30)).count
        print("renamed → \(renamed?.lastPathComponent ?? "nil"): \(listed?.title ?? "not listed"), \(listed.map { "\($0.kind)" } ?? "-"), " +
              "game \(listed?.game ?? "none"), cleanup removed \(removed)")
        // (a renamed clip's name and game live on the file, so they're checked before it's removed)
        let ok = renamed?.lastPathComponent == "insane- clutch.mp4" && listed?.title == "insane- clutch" && listed?.kind == .replay
            && listed?.game == "Minecraft" && removed == 0
        try? fm.removeItem(at: d)
        if !ok { print("FAIL rename") }
        return ok
    }

    /// Only Afterimage's own files older than the limit go; everything else stays.
    @MainActor private static func testFolders(dir: URL) -> Bool {
        let fm = FileManager.default, root = dir.appendingPathComponent("folders-test", isDirectory: true)
        try? fm.removeItem(at: root)
        defer { try? fm.removeItem(at: root) }
        var ok = true
        func check(_ good: Bool, _ what: String) { if !good { print("FAIL folders: \(what)"); ok = false } }
        do {
            check(ClipFolders.name(for: "MINECRAFT") == "MINECRAFT" && ClipFolders.name(for: "A/B: C.") == "A-B- C" && ClipFolders.name(for: nil) == nil && ClipFolders.name(for: "..") == nil, "names")
            check(ClipFolders.name(for: "sessions") == "sessions (game)" && ClipFolders.name(for: "Blur") == "Blur (game)" && ClipFolders.name(for: "UPSCALED") == "UPSCALED (game)", "a game named like one of ours")
            let now = Date(), stamp = "2026-01-01 at 10.00.00"
            func clip(_ folder: String?, _ name: String, days: Double, game: String? = nil) throws -> URL {
                let url = try ClipFolders.make(folder, in: root).appendingPathComponent(name)
                try Data(count: 1000).write(to: url)
                let date = now.addingTimeInterval(-days * 86_400)
                try fm.setAttributes([.creationDate: date, .modificationDate: date], ofItemAtPath: url.path)
                ClipTags.set(url, .game, game)
                return url
            }
            let loose = try clip(nil, "Replay \(stamp).mp4", days: 5, game: "Minecraft"), game = try clip("Minecraft", "Replay \(stamp).mp4", days: 5, game: "Minecraft")
            let session = try clip("Sessions", "Session \(stamp).mp4", days: 5, game: "Minecraft"), new = try clip("Sessions", "Replay 2026-01-04 at 10.00.00.mp4", days: 1)
            let starred = try clip("Sessions", "Replay 2026-01-02 at 10.00.00.mp4", days: 5), blurred = try clip("Blur", "Replay \(stamp) (blur).mp4", days: 5, game: "Minecraft")
            ClipTags.set(starred, .favorite, "1")
            let other = root.appendingPathComponent("Backup", isDirectory: true), theirs = other.appendingPathComponent("Replay \(stamp).mp4")
            try fm.createDirectory(at: other, withIntermediateDirectories: true)
            try fm.copyItem(at: loose, to: theirs)

            let listed = ClipLibrary.recent(in: root, excluding: nil, limit: .max)
            check(listed.total == 6 && !listed.items.contains { $0.url.path.contains("/Backup/") } && listed.games == ["Minecraft"], "the gallery has \(listed.total)")
            check(ClipStorage.scan(root, prefixes: [], busy: nil).count == 6, "the space clips take")
            func home(_ url: URL, _ made: String? = nil) throws -> String { try ClipFolders.home(for: url, game: ClipItem(url: url, date: .now).game, made: made, in: root).lastPathComponent }
            check(try home(loose) == "Minecraft" && home(session) == "Minecraft" && home(new) == "folders-test" && home(blurred) == "Blur" && home(game, "Blur") == "Blur" && home(blurred, "Upscaled") == "Upscaled" && home(theirs) == "Backup", "where copies go")
            for folder in [root, game.deletingLastPathComponent()] {
                do { try Backup.copy(game, to: folder); check(false, "backed up into the clips folder") } catch {}
            }

            // A session of three games: a minute of Roblox, then Minecraft, and Portal only bookmarked.
            var games = ClipGames()
            for (name, from, to) in [("Roblox", 0.0, 30.0), ("Roblox", 30, 60), ("", 60, 70), ("Minecraft", 70, 200), ("Portal", 250, 260)] { games.add(name, from: from, to: to) }
            check(games.text == "0-60000:Roblox\n70000-200000:Minecraft\n250000-260000:Portal" && ClipGames(games.text) == games && ClipGames("x\n5-2:A") == nil, "games: \(games.text)")
            check(games.most() == "Minecraft" && games.most(in: 50...75) == "Roblox" && games.most(in: 61...65) == nil && games.part(from: 40, to: 80).text == "0-20000:Roblox\n30000-40000:Minecraft", "the game of a part")
            let started = Date(timeIntervalSince1970: 1_767_100_000)
            ClipTags.set(session, .games, games.text)
            ClipTags.set(session, .span, "1767100000000-1767100300000")
            let item = ClipItem(url: session, date: now)
            check(item.kind == .replay && item.displayName == "Session 10.00.00" && Cleanup.isAutoNamed(session), "a session's name")
            func place(_ clip: URL, _ part: ClosedRange<Double>, _ labels: [String], _ made: String? = nil) throws -> String {
                let p = try ClipFolders.place(for: clip, part: part, labels: labels, made: made, in: root) { $0 }
                return PhoneSite.name(of: p.url, in: root)
            }
            let at = { (s: Double) in Cleanup.stamp(started + s) }
            check(try place(session, 10...20, ["trimmed"]) == "Roblox/Roblox \(at(10)).mp4", "a trim of a session")
            check(try place(session, 80...90, ["trimmed", "HEVC", "blur"], "Blur") == "Blur/Minecraft \(at(80)) (HEVC, blur).mp4", "a blurred one")
            check(try place(session, 250...255, ["trimmed", "4K", "blur"], "Upscaled") == "Upscaled/Portal \(at(250)) (4K, blur).mp4", "a blurred one in 4K")
            check(try place(session, 62...64, ["trimmed"]) == "Minecraft/Minecraft \(at(62)).mp4", "a part without a game of its own")
            fm.createFile(atPath: try ClipFolders.make("Roblox", in: root).appendingPathComponent("Roblox \(at(10)).mp4").path, contents: Data())
            check(try place(session, 10...20, ["trimmed"]) == "Roblox/Roblox \(at(10)) (2).mp4", "the same name twice")
            check(try place(loose, 1...2, ["trimmed"]) == "Minecraft/Replay \(stamp) (trimmed).mp4", "a trim of a clip")
            try fm.removeItem(at: root.appendingPathComponent("Roblox"))

            let java = try clip(nil, "Replay 2026-01-02 at 10.00.00.mp4", days: 1, game: "java")
            check(ClipItem(url: java, date: now).game == "Minecraft" && AppTarget.gameName("Roblox") == "Roblox", "Minecraft's Java")
            try fm.removeItem(at: java)

            let site = PhoneSite(key: "k", dir: root, prefixes: [])
            func phone(_ name: String) -> URL? {
                if case .file(let url, _, _) = site.answer("/k/clip/" + name.addingPercentEncoding(withAllowedCharacters: .alphanumerics)!) { url } else { nil }
            }
            check(PhoneSite.name(of: game, in: root) == "Minecraft/Replay \(stamp).mp4" && phone(PhoneSite.name(of: game, in: root))?.path == game.path && phone("Replay \(stamp).mp4")?.path == loose.path, "a phone gets a clip in a folder")
            for name in ["Backup/Replay \(stamp).mp4", "../folders-test/Replay \(stamp).mp4", "Minecraft/../Replay \(stamp).mp4", "/Replay \(stamp).mp4", "Minecraft/.afterimage", "Minecraft"] { check(phone(name) == nil, "a phone got \(name)") }

            var trashed: [URL] = []
            let first = Cleanup.runAll(in: root, olderThan: nil, sessions: 3, forGood: false, now: now) { trashed.append($0) }
            check(first.count == 1 && trashed.map(\.standardizedFileURL.path) == [session.standardizedFileURL.path] && fm.fileExists(atPath: session.path), "only the old session goes to the Trash: \(trashed)")
            check(Cleanup.runAll(in: root, olderThan: nil, sessions: nil, forGood: true, now: now).count == 0, "nothing's deleted while it's off")
            check(Cleanup.runAll(in: root, olderThan: nil, sessions: 3, forGood: true, now: now) { _ in check(false, "used the Trash") }.count == 1 && !fm.fileExists(atPath: session.path), "deleting for good")
            check(Cleanup.runAll(in: root, olderThan: 4, sessions: 3, forGood: true, now: now).count == 3, "old clips in every folder")
            check([new, starred, theirs].allSatisfy { fm.fileExists(atPath: $0.path) }, "deleted what should stay")
        } catch { check(false, "\(error)") }
        print("folders: \(ok ? "ok" : "failed")")
        return ok
    }

    private static func testCleanup(dir: URL) -> Bool {
        let fm = FileManager.default
        let d = dir.appendingPathComponent("cleanup-test")
        try? fm.removeItem(at: d)
        try? fm.createDirectory(at: d, withIntermediateDirectories: true)
        let fresh = Settings.defaultClipsFolder(in: d).lastPathComponent
        try? fm.createDirectory(at: d.appendingPathComponent("Rewind"), withIntermediateDirectories: true)
        guard fresh == "Afterimage", Settings.defaultClipsFolder(in: d).lastPathComponent == "Rewind" else { print("FAIL clips folder: old name"); return false }
        let now = Date()
        let files: [(String, Double, Bool)] = [ // name, age in days, should be removed
            ("Replay 2026-01-01 at 10.00.00.mp4", 20, true),
            ("Recording 2026-01-01 at 10.00.00.mp4", 15, true),
            ("Screenshot 2026-01-01 at 10.00.00.png", 30, true),
            ("Replay 2026-01-10 at 10.00.00.mp4", 13, false),
            ("Recording in progress.mp4", 40, false), // passed as `keep`
            ("Holiday video.mp4", 99, false),
            ("Replay best clutch.mp4", 99, false),                   // renamed
            ("Replay notes.txt", 99, false),
            (".mixing-ABC.mp4", 99, false),
            ("Roblox 2026-01-01 at 10.00.00 (trimmed).mp4", 20, true), // app name Afterimage used
            ("Roblox notes.mp4", 99, false),                         // no date stamp
            ("Minecraft 2026-01-01 at 10.00.00.mp4", 99, false),     // app name Afterimage never used
        ]
        for (name, age, _) in files {
            let url = d.appendingPathComponent(name)
            fm.createFile(atPath: url.path, contents: Data(count: 1000))
            let date = now.addingTimeInterval(-age * 86_400)
            try? fm.setAttributes([.creationDate: date, .modificationDate: date], ofItemAtPath: url.path)
        }
        let r = Cleanup.run(in: d, olderThan: 14, now: now,
                            keep: [d.appendingPathComponent("Recording in progress.mp4")], appPrefixes: ["Roblox"],
                            remove: { try fm.removeItem(at: $0) })
        var ok = r.count == 4 && r.bytes == 4000
        let names: [(String, String?)] = [("Roblox 2026-11-13 at 16.53.58.mp4", "Roblox"),
                                          ("Sea of Thieves 2026-11-13 at 16.53.58 (2).png", "Sea of Thieves"),
                                          ("Replay 2026-11-13 at 16.53.58.mp4", nil), ("Holiday.mp4", nil)]
        for (name, want) in names where Cleanup.appPrefix(of: name) != want {
            print("FAIL app name of \(name): \(Cleanup.appPrefix(of: name) ?? "nil")"); ok = false
        }
        for (name, _, gone) in files where fm.fileExists(atPath: d.appendingPathComponent(name).path) == gone {
            print("FAIL cleanup: \(name) should \(gone ? "be removed" : "stay")"); ok = false
        }
        print("cleanup: removed \(r.count) of \(files.count) files (\(r.bytes) bytes)\(ok ? "" : " FAIL")")
        try? fm.removeItem(at: d)
        return ok
    }

    private static func fill(_ pb: CVPixelBuffer, luma: UInt8) {
        CVPixelBufferLockBaseAddress(pb, [])
        defer { CVPixelBufferUnlockBaseAddress(pb, []) }
        for plane in 0..<CVPixelBufferGetPlaneCount(pb) {
            guard let p = CVPixelBufferGetBaseAddressOfPlane(pb, plane) else { continue }
            memset(p, Int32(plane == 0 ? luma : 128),
                   CVPixelBufferGetBytesPerRowOfPlane(pb, plane) * CVPixelBufferGetHeightOfPlane(pb, plane))
        }
    }

    private static func makeAudio(fmt: CMAudioFormatDescription, frames: Int, startFrame: Int64, pts: CMTime, hz: Float) -> CMSampleBuffer? {
        let abl = AudioBufferList.allocate(maximumBuffers: 2)
        defer { free(abl.unsafeMutablePointer) }
        var storage: [UnsafeMutablePointer<Float>] = []
        guard let asbd = fmt.audioStreamBasicDescription else { return nil }
        let channels = Int(asbd.mChannelsPerFrame)
        abl.count = channels
        for ch in 0..<channels {
            let p = UnsafeMutablePointer<Float>.allocate(capacity: frames)
            for n in 0..<frames { p[n] = 0.2 * sin(2 * .pi * hz * Float(startFrame + Int64(n)) / 48_000) }
            storage.append(p)
            abl[ch] = AudioBuffer(mNumberChannels: 1, mDataByteSize: UInt32(frames * 4), mData: p)
        }
        defer { storage.forEach { $0.deallocate() } }
        var timing = CMSampleTimingInfo(duration: CMTime(value: 1, timescale: Int32(asbd.mSampleRate)), presentationTimeStamp: pts, decodeTimeStamp: .invalid)
        var sb: CMSampleBuffer?
        CMSampleBufferCreate(allocator: nil, dataBuffer: nil, dataReady: false, makeDataReadyCallback: nil, refcon: nil,
                             formatDescription: fmt, sampleCount: frames, sampleTimingEntryCount: 1, sampleTimingArray: &timing,
                             sampleSizeEntryCount: 0, sampleSizeArray: nil, sampleBufferOut: &sb)
        guard let sb, CMSampleBufferSetDataBufferFromAudioBufferList(sb, blockBufferAllocator: nil, blockBufferMemoryAllocator: nil,
                                                                      flags: 0, bufferList: abl.unsafePointer) == noErr else { return nil }
        return sb
    }

    /// The trimmer's Sound row on a clip with the clip's own sound + mic, the mic, and Discord: the chips it
    /// offers, and saving only the mic, only Discord, or the two mixed.
    private static func testSounds(_ source: URL) -> Bool {
        var ok = true
        let names = wait { await SoundTracks.names(of: source) }
        let sources = SoundTracks.sources(names)
        let shown = sources.map { "\($0.name)\($0.on ? "" : " (off)")" }
        print("sound chips:", shown.joined(separator: ", "))
        if shown != ["Discord", "Mic"] { print("FAIL sound chips"); ok = false }
        if SoundTracks.choose(sources, on: [1, 2]) != nil { print("FAIL as recorded should keep every track"); ok = false }
        // [1, 2] is "as recorded" in the trimmer; mixing two tracks is checked through the plan directly.
        for (on, want) in [([1], ["Mic"]), ([2], ["Discord"]), ([1, 2], ["Mic + Discord"]), ([], [])] as [([Int], [String])] {
            let choice = on.count == 2 ? on : SoundTracks.choose(sources, on: Set(on)) ?? [-1]
            let dest = source.deletingLastPathComponent().appendingPathComponent("selftest-sound-\(want.first ?? "none").mp4")
            try? FileManager.default.removeItem(at: dest)
            let err: Error? = wait {
                do { try await SoundTracks.rewrite(source, to: dest, plan: SoundTracks.plan(for: choice, names: names)); return nil }
                catch { return error }
            }
            if let err { print("FAIL saving sound \(want): \(err)"); ok = false; continue }
            print("sound \(want.isEmpty ? "none" : want[0]):", terminator: " ")
            if !inspect(dest, audioTracks: want.count, allowNoAudio: want.isEmpty) || !checkNames(dest, want) { ok = false }
            try? FileManager.default.removeItem(at: dest)
        }
        // Volume: one track at 50% is half as loud, boosted it's louder but never reaches clipping.
        if SoundTracks.choose(sources, on: [1, 2], volumes: [1: 150]) != [2, 1] { print("FAIL a changed volume should re-save the sound"); ok = false }
        if SoundTracks.softLimit(0.5) != 0.5 || SoundTracks.softLimit(-9) < -1 || SoundTracks.softLimit(9) > 1 { print("FAIL soft limit"); ok = false }
        var peaks: [Int: Float] = [:]
        for percent in [100, 50, 200] {
            let dest = source.deletingLastPathComponent().appendingPathComponent("selftest-volume-\(percent).mp4")
            try? FileManager.default.removeItem(at: dest)
            let peak: Float? = wait {
                do {
                    try await SoundTracks.rewrite(source, to: dest, plan: [([1], "Mic")], volumes: [1: percent])
                    let asset = AVURLAsset(url: dest)
                    let reader = try AVAssetReader(asset: asset)
                    let out = AVAssetReaderTrackOutput(track: try await asset.loadTracks(withMediaType: .audio)[0], outputSettings: [
                        AVFormatIDKey: kAudioFormatLinearPCM, AVLinearPCMBitDepthKey: 32, AVLinearPCMIsFloatKey: true,
                        AVLinearPCMIsNonInterleaved: false,
                    ])
                    reader.add(out)
                    reader.startReading()
                    var peak: Float = 0
                    while let s = out.copyNextSampleBuffer() {
                        try s.withAudioBufferList { list, _ in for b in list { for v in UnsafeBufferPointer<Float>(b) { peak = max(peak, abs(v)) } } }
                    }
                    return peak
                } catch { return nil }
            }
            peaks[percent] = peak
            try? FileManager.default.removeItem(at: dest)
        }
        if let full = peaks[100], let half = peaks[50], let double = peaks[200] {
            print(String(format: "volume peaks: 50%% %.3f, 100%% %.3f, 200%% %.3f", half, full, double))
            if abs(half - full / 2) > full * 0.1 || double <= full * 1.2 || double > 1.02 { print("FAIL volume"); ok = false }
        } else { print("FAIL saving a changed volume"); ok = false }
        return ok
    }

    private static func checkNames(_ url: URL, _ want: [String]) -> Bool {
        let names = wait { await SoundTracks.names(of: url) }
        if names != want { print("FAIL track names \(names), wanted \(want)"); return false }
        return true
    }

    private static func wait<T>(_ work: @escaping @Sendable () async -> T) -> T {
        let sem = DispatchSemaphore(value: 0)
        nonisolated(unsafe) var result: T?
        Task { result = await work(); sem.signal() }
        sem.wait()
        return result!
    }

    /// The same for work that needs the main thread, which `wait` would hold up.
    private static func waitForMain<T>(_ work: @escaping @MainActor () async -> T) -> T {
        var result: T?
        Task { @MainActor in result = await work() }
        while result == nil { RunLoop.main.run(mode: .default, before: Date().addingTimeInterval(0.01)) }
        return result!
    }

    private static func inspect(_ url: URL, audioTracks: Int, allowNoAudio: Bool = false) -> Bool {
        let sem = DispatchSemaphore(value: 0)
        var ok = false
        Task {
            do {
                let asset = AVURLAsset(url: url)
                let dur = try await asset.load(.duration).seconds
                let v = try await asset.loadTracks(withMediaType: .video)
                let a = try await asset.loadTracks(withMediaType: .audio)
                var frames = 0
                if let vt = v.first {
                    let reader = try AVAssetReader(asset: asset)
                    let out = AVAssetReaderTrackOutput(track: vt, outputSettings: [kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange])
                    reader.add(out); reader.startReading()
                    while out.copyNextSampleBuffer() != nil { frames += 1 }
                    if reader.status == .failed { throw reader.error! }
                }
                var audioDur = 0.0, videoDur = 0.0
                if let at = a.first { audioDur = try await at.load(.timeRange).duration.seconds }
                if let vt = v.first { videoDur = try await vt.load(.timeRange).duration.seconds }
                let size = (try? FileManager.default.attributesOfItem(atPath: url.path)[.size] as? Int) ?? 0
                print(String(format: "%@: %.2fs, %d video track(s), %d decoded frames, %d audio track(s) (audio %.2fs / video %.2fs), %d KB",
                             url.lastPathComponent, dur, v.count, frames, a.count, audioDur, videoDur, size / 1024))
                ok = v.count == 1 && a.count == audioTracks && frames > 0 && dur > 0.5 && (allowNoAudio && a.isEmpty || abs(audioDur - videoDur) < 0.25)
            } catch { print("FAIL inspect \(url.lastPathComponent): \(error)") }
            sem.signal()
        }
        sem.wait()
        return ok
    }
}
