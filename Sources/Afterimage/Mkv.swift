import AppKit
import AVFoundation
import UniformTypeIdentifiers

/// An MKV's tracks and where each of their frames is. One that was cut off (a crash, a full drive) has all it got to.
struct MkvFile {
    struct Frame { var offset, size: Int; var time: Int64; var key: Bool } // nanoseconds
    struct Track {
        var number = 0, isVideo = false, codec = "", name = ""
        var setup = Data()
        var width = 0, height = 0, rate = 8000.0, channels = 1
        /// How much the sound's decoder makes before the real sound starts, in nanoseconds. The times are that much late.
        var delay: Int64 = 0
        /// The colours' matrix, range, transfer and primaries, as numbered in H.273.
        var colors: [Int: Int] = [:]
        /// Bytes left out at the start of every frame.
        var stripped = Data()
        var readable = true
        var frames: [Frame] = []
    }
    let data: Data
    private(set) var tracks: [Track] = []

    init(_ url: URL) throws {
        data = try Data(contentsOf: url, options: .alwaysMapped)
        guard data.count > 4, element(at: 0, end: data.count)?.id == 0x1A45DFA3 else { throw AppError("This isn't an MKV file.") }
        var pos = 0, scale: Int64 = 1_000_000, cluster: Int64 = 0
        var last: (track: Int, count: Int)?
        // The big parts are walked straight through, so it doesn't matter when one has no size or ends early.
        while let e = element(at: pos, end: data.count) {
            switch e.id {
            case 0x18538067, 0x1549A966, 0x1654AE6B, 0x1F43B675, 0xA0: pos = e.start; continue // segment, info, tracks, cluster, block group
            default: break
            }
            guard let end = e.end, end <= data.count else { break }
            switch e.id {
            case 0x2AD7B1: scale = Int64(number(e.start, end))
            case 0xAE: tracks.append(track(e.start, end))
            case 0xE7: cluster = Int64(number(e.start, end))
            case 0xA3, 0xA1: last = block(e.start, end, simple: e.id == 0xA3, cluster: cluster, scale: scale)
            case 0xFB: // the block before this needs another one
                if let last { for i in 0..<last.count { tracks[last.track].frames[tracks[last.track].frames.count - 1 - i].key = false } }
            default: break
            }
            pos = end
        }
    }

    func bytes(_ f: Frame, of t: Track) -> Data { t.stripped + data[f.offset..<f.offset + f.size] }

    /// `end` is nil when the element doesn't say how long it is.
    private func element(at pos: Int, end: Int) -> (id: Int, start: Int, end: Int?)? {
        guard let (id, n) = vint(pos, end, keepMarker: true), let (size, m) = vint(pos + n, end) else { return nil }
        let start = pos + n + m
        return (id, start, size == (1 << (7 * m)) - 1 || size > Int.max - start ? nil : start + size)
    }

    private func vint(_ pos: Int, _ end: Int, keepMarker: Bool = false) -> (value: Int, length: Int)? {
        guard pos < end, data[pos] != 0 else { return nil }
        let n = data[pos].leadingZeroBitCount + 1
        guard pos + n <= end else { return nil }
        let first = keepMarker ? Int(data[pos]) : Int(data[pos]) & ((1 << (8 - n)) - 1)
        return (data[pos + 1..<pos + n].reduce(first) { $0 << 8 | Int($1) }, n)
    }

    private func number(_ start: Int, _ end: Int) -> Int { data[start..<min(end, start + 8)].reduce(0) { $0 << 8 | Int($1) } }
    private func float(_ start: Int, _ end: Int) -> Double {
        let bits = UInt64(bitPattern: Int64(number(start, end)))
        return end - start == 4 ? Double(Float(bitPattern: UInt32(truncatingIfNeeded: bits))) : Double(bitPattern: bits)
    }

    private func track(_ start: Int, _ end: Int) -> Track {
        var t = Track()
        func read(_ start: Int, _ end: Int) {
            var pos = start
            while let e = element(at: pos, end: end), let stop = e.end, stop <= end {
                switch e.id {
                case 0xD7: t.number = number(e.start, stop)
                case 0x83: t.isVideo = number(e.start, stop) == 1
                case 0x86: t.codec = String(decoding: data[e.start..<stop], as: UTF8.self)
                case 0x63A2: t.setup = Data(data[e.start..<stop])
                case 0x536E: t.name = String(decoding: data[e.start..<stop], as: UTF8.self)
                case 0xB0: t.width = number(e.start, stop)
                case 0xBA: t.height = number(e.start, stop)
                case 0x55B1, 0x55B9, 0x55BA, 0x55BB: t.colors[e.id] = number(e.start, stop)
                case 0xB5: t.rate = float(e.start, stop)
                case 0x56AA: t.delay = Int64(number(e.start, stop))
                case 0x9F: t.channels = number(e.start, stop)
                case 0x5034: t.readable = false; read(e.start, stop) // compressed, by zlib unless it says otherwise
                case 0x4254: t.readable = number(e.start, stop) == 3 // only the start of each frame, and it's right here:
                case 0x4255: t.stripped = Data(data[e.start..<stop])
                case 0x5035: t.readable = false // encrypted
                case 0xE0, 0xE1, 0x55B0, 0x6D80, 0x6240: read(e.start, stop)
                default: break
                }
                pos = stop
            }
        }
        read(start, end)
        return t
    }

    /// One block: a frame, or several laced together. Returns where they went.
    private mutating func block(_ start: Int, _ end: Int, simple: Bool, cluster: Int64, scale: Int64) -> (track: Int, count: Int)? {
        guard let (n, length) = vint(start, end), start + length + 3 <= end, let i = tracks.firstIndex(where: { $0.number == n }) else { return nil }
        var pos = start + length
        let time = (cluster + Int64(Int16(truncatingIfNeeded: number(pos, pos + 2)))) * scale, flags = data[pos + 2]
        pos += 3
        var sizes: [Int] = []
        if flags & 6 != 0 {
            guard pos < end else { return nil }
            let more = Int(data[pos]); pos += 1
            switch flags & 6 {
            case 2: // each size as a row of 255s and a rest
                for _ in 0..<more {
                    var size = 0, b = 255
                    while b == 255, pos < end { b = Int(data[pos]); size += b; pos += 1 }
                    sizes.append(size)
                }
            case 6: // the first size, then how much each next one differs
                for k in 0..<more {
                    guard let (v, m) = vint(pos, end) else { return nil }
                    sizes.append(k == 0 ? v : sizes[k - 1] + v - ((1 << (7 * m - 1)) - 1)); pos += m
                }
            default: sizes = Array(repeating: (end - pos) / (more + 1), count: more)
            }
        }
        sizes.append(end - pos - sizes.reduce(0, +))
        guard sizes.allSatisfy({ $0 >= 0 }) else { return nil }
        for size in sizes { tracks[i].frames.append(Frame(offset: pos, size: size, time: time, key: !simple || flags & 0x80 != 0)); pos += size }
        return (i, sizes.count)
    }
}

/// Puts an MKV's video and sound in an MP4 without re-encoding, so it's quick and looks the same.
enum MkvConverter {
    /// Picks MKVs and saves them as MP4s in the clips folder. The originals stay.
    @MainActor static func pick() {
        let panel = NSOpenPanel()
        panel.title = "Convert MKV to MP4"
        panel.message = "The MP4s go in your clips folder. The originals are kept."
        panel.prompt = "Convert"
        panel.allowedContentTypes = [.init(filenameExtension: "mkv")!]
        panel.allowsMultipleSelection = true
        panel.directoryURL = Settings.shared.outputDirectory
        NSApp.activate()
        guard panel.runModal() == .OK else { return }
        let files = panel.urls, folder = Settings.shared.outputDirectory
        Toast.show("Converting to MP4…", files.count == 1 ? files[0].lastPathComponent : "\(files.count) files", icon: "arrow.triangle.2.circlepath", tint: Theme.accent)
        Task {
            for file in files {
                do {
                    let dest = output(for: file, in: folder)
                    try await convert(file, to: dest)
                    ClipTags.set(dest, .kind, ClipItem.Kind.recording.tag) // its name can't say it belongs in the gallery
                    ClipLibrary.shared.refreshIfShown()
                    Toast.show("Saved as MP4", dest.lastPathComponent, icon: "checkmark", tint: Theme.accent) { OverlayController.shared.show(preview: dest) }
                } catch { Toast.error("Couldn't convert \(file.lastPathComponent)", error) }
            }
        }
    }

    static func output(for file: URL, in folder: URL) -> URL {
        let name = file.deletingPathExtension().lastPathComponent
        var dest = folder.appendingPathComponent("\(name).mp4"), n = 2
        while FileManager.default.fileExists(atPath: dest.path) { dest = folder.appendingPathComponent("\(name) \(n).mp4"); n += 1 }
        return dest
    }

    static func convert(_ source: URL, to dest: URL) async throws {
        let mkv = try MkvFile(source)
        guard let video = mkv.tracks.first(where: { $0.isVideo && !$0.frames.isEmpty }), let start = video.frames.map(\.time).min() else { throw AppError("This file has no video.") }
        let sounds = mkv.tracks.filter { !$0.isVideo && $0.codec.hasPrefix("A_") && !$0.frames.isEmpty }
        // shortcut: only AAC sound, what OBS records. Others would have to be decoded and encoded again.
        if let other = sounds.first(where: { !$0.codec.hasPrefix("A_AAC") || $0.setup.isEmpty }) { throw AppError("Its sound is \(other.codec.dropFirst(2)). Only AAC sound can go in the MP4.") }
        guard ([video] + sounds).allSatisfy(\.readable) else { throw AppError("This file is compressed or encrypted in a way that can't be read.") }

        let tmp = dest.deletingLastPathComponent().appendingPathComponent(".converting-\(UUID().uuidString).mp4")
        defer { try? FileManager.default.removeItem(at: tmp) }
        let writer = try AVAssetWriter(outputURL: tmp, fileType: .mp4)
        writer.shouldOptimizeForNetworkUse = true
        var jobs: [(AVAssetWriterInput, (Int) -> CMSampleBuffer?)] = []
        func add(_ t: MkvFile.Track, _ format: CMFormatDescription, _ times: [CMSampleTimingInfo]) throws -> AVAssetWriterInput {
            let input = AVAssetWriterInput(mediaType: t.isVideo ? .video : .audio, outputSettings: nil, sourceFormatHint: format)
            input.expectsMediaDataInRealTime = false
            guard writer.canAdd(input) else { throw AppError("This video can't go in an MP4.") }
            writer.add(input)
            var timeline = SoundTimeline()
            jobs.append((input, { i in
                guard t.frames.indices.contains(i), let s = sample(mkv.bytes(t.frames[i], of: t), format, times[i], key: t.frames[i].key) else { return nil }
                if t.isVideo { return s }
                AACTrackEncoder.noteWarmUp(s)
                return timeline.place(s)
            }))
            return input
        }
        _ = try add(video, try videoFormat(video), videoTimes(video.frames.map(\.time)))
        let inputs = try sounds.map { t in
            let input = try add(t, try soundFormat(t), soundTimes(t))
            input.metadata = SoundTracks.metadata(name: t.name)
            return input
        }
        SoundTracks.group(inputs, in: writer)

        guard writer.startWriting() else { throw writer.error ?? AppError("Couldn't start writing.") }
        writer.startSession(atSourceTime: CMTime(value: start, timescale: 1_000_000_000))
        await withCheckedContinuation { (done: CheckedContinuation<Void, Never>) in
            let group = DispatchGroup()
            for (n, (input, next)) in jobs.enumerated() {
                var i = 0, finished = false
                group.enter()
                input.requestMediaDataWhenReady(on: DispatchQueue(label: "rewind.mkv.\(n)")) {
                    while !finished, input.isReadyForMoreMediaData {
                        if let s = next(i), input.append(s) { i += 1; continue }
                        finished = true
                        input.markAsFinished()
                        group.leave()
                    }
                }
            }
            group.notify(queue: .global()) { done.resume() }
        }
        await writer.finishWriting()
        guard writer.status == .completed else { throw writer.error ?? AppError("Writing the MP4 failed.") }
        try FileManager.default.moveItem(at: tmp, to: dest)
    }

    /// An MKV only says when each frame is shown. Frames that are kept out of order also need a time to be decoded at:
    /// the same times in order, early enough that none is shown before it.
    static func decodeTimes(_ shown: [Int64]) -> [Int64] {
        let sorted = shown.sorted(), early = zip(sorted, shown).map { $0 - $1 }.max() ?? 0
        return sorted.map { $0 - early }
    }

    private static func videoTimes(_ shown: [Int64]) -> [CMSampleTimingInfo] {
        let decode = decodeTimes(shown), time = { CMTime(value: $0, timescale: 1_000_000_000) }
        return shown.indices.map { i in
            let length = i + 1 < decode.count ? decode[i + 1] - decode[i] : i > 0 ? decode[i] - decode[i - 1] : 16_666_667
            return CMSampleTimingInfo(duration: time(length), presentationTimeStamp: time(shown[i]), decodeTimeStamp: time(decode[i]))
        }
    }

    /// Sound is counted in samples: an MKV's own times are rounded to a millisecond, which would leave tiny gaps.
    private static func soundTimes(_ t: MkvFile.Track) -> [CMSampleTimingInfo] {
        let rate = CMTimeScale(t.rate)
        var next: Int64?
        return t.frames.map { f in
            let own = Int64((Double(f.time - t.delay) / 1e9 * t.rate).rounded())
            let at = next.flatMap { abs($0 - own) < Int64(t.rate / 10) || own < $0 ? $0 : nil } ?? own
            next = at + 1024
            return CMSampleTimingInfo(duration: CMTime(value: 1024, timescale: rate), presentationTimeStamp: CMTime(value: at, timescale: rate), decodeTimeStamp: .invalid)
        }
    }

    private static func videoFormat(_ t: MkvFile.Track) throws -> CMFormatDescription {
        let (type, box): (CMVideoCodecType, String) = switch t.codec {
        case "V_MPEG4/ISO/AVC": (kCMVideoCodecType_H264, "avcC")
        case "V_MPEGH/ISO/HEVC": (kCMVideoCodecType_HEVC, "hvcC")
        case "V_AV1": (kCMVideoCodecType_AV1, "av1C")
        default: throw AppError("Its video is \(t.codec.dropFirst(2)). Only H.264, HEVC and AV1 can go in the MP4.")
        }
        guard !t.setup.isEmpty else { throw AppError("The video's setup is missing from this file.") }
        var extensions: [CFString: Any] = [kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms: [box: t.setup]]
        let known = { (id: Int) in t.colors[id].flatMap { $0 == 2 ? nil : Int32($0) } } // 2: not given
        if let p = known(0x55BB), let name = CVColorPrimariesGetStringForIntegerCodePoint(p) { extensions[kCMFormatDescriptionExtension_ColorPrimaries] = name.takeUnretainedValue() }
        if let p = known(0x55BA), let name = CVTransferFunctionGetStringForIntegerCodePoint(p) { extensions[kCMFormatDescriptionExtension_TransferFunction] = name.takeUnretainedValue() }
        if let p = known(0x55B1), let name = CVYCbCrMatrixGetStringForIntegerCodePoint(p) { extensions[kCMFormatDescriptionExtension_YCbCrMatrix] = name.takeUnretainedValue() }
        if t.colors[0x55B9] == 2 { extensions[kCMFormatDescriptionExtension_FullRangeVideo] = true }
        var format: CMFormatDescription?
        CMVideoFormatDescriptionCreate(allocator: nil, codecType: type, width: Int32(t.width), height: Int32(t.height), extensions: extensions as CFDictionary, formatDescriptionOut: &format)
        guard let format else { throw AppError("The video's setup can't be read.") }
        return format
    }

    private static func soundFormat(_ t: MkvFile.Track) throws -> CMFormatDescription {
        var about = AudioStreamBasicDescription(mSampleRate: t.rate, mFormatID: kAudioFormatMPEG4AAC, mFormatFlags: 0, mBytesPerPacket: 0, mFramesPerPacket: 1024,
                                                mBytesPerFrame: 0, mChannelsPerFrame: UInt32(t.channels), mBitsPerChannel: 0, mReserved: 0)
        // The setup goes in an ES descriptor, as in an MP4.
        let setup = [5, UInt8(clamping: t.setup.count)] + [UInt8](t.setup.prefix(100))
        let decoder = [4, UInt8(13 + setup.count), 0x40, 0x15] + [UInt8](repeating: 0, count: 11) + setup
        let cookie = [3, UInt8(3 + decoder.count + 3), 0, 0, 0] + decoder + [6, 1, 2]
        var format: CMFormatDescription?
        CMAudioFormatDescriptionCreate(allocator: nil, asbd: &about, layoutSize: 0, layout: nil, magicCookieSize: cookie.count, magicCookie: cookie, extensions: nil, formatDescriptionOut: &format)
        guard let format else { throw AppError("The sound's setup can't be read.") }
        return format
    }

    private static func sample(_ data: Data, _ format: CMFormatDescription, _ timing: CMSampleTimingInfo, key: Bool) -> CMSampleBuffer? {
        var block: CMBlockBuffer?, out: CMSampleBuffer?, timing = timing, size = data.count
        guard CMBlockBufferCreateWithMemoryBlock(allocator: nil, memoryBlock: nil, blockLength: size, blockAllocator: nil, customBlockSource: nil, offsetToData: 0,
                                                 dataLength: size, flags: kCMBlockBufferAssureMemoryNowFlag, blockBufferOut: &block) == noErr, let block,
              data.withUnsafeBytes({ CMBlockBufferReplaceDataBytes(with: $0.baseAddress!, blockBuffer: block, offsetIntoDestination: 0, dataLength: size) }) == noErr,
              CMSampleBufferCreateReady(allocator: nil, dataBuffer: block, formatDescription: format, sampleCount: 1, sampleTimingEntryCount: 1, sampleTimingArray: &timing,
                                        sampleSizeEntryCount: 1, sampleSizeArray: &size, sampleBufferOut: &out) == noErr, let out else { return nil }
        if !key, let all = CMSampleBufferGetSampleAttachmentsArray(out, createIfNecessary: true) as? [NSMutableDictionary] { all[0][kCMSampleAttachmentKey_NotSync] = true }
        return out
    }
}
