import AVFoundation
import os

/// What Trim saves: the original stream (no re-encode) or a new encode in another codec.
enum ExportFormat: String, CaseIterable, Identifiable {
    /// `uhd`: enlarged to 4K with sharp pixels, for YouTube, which gives those a much better picture.
    case original, h264, hevc, uhd
    var id: String { rawValue }

    var label: String {
        switch self {
        case .original: "Original"
        case .h264: "H.264"
        case .hevc: "HEVC"
        case .uhd: "4K"
        }
    }

    var codecType: AVVideoCodecType? {
        switch self {
        case .original: nil
        case .h264: .h264
        case .hevc, .uhd: .hevc // H.264 on a graphics card stops at 4096 pixels wide
        }
    }

    var about: String {
        switch self {
        case .original: "Keep the original video, no re-encoding"
        case .h264, .hevc: "Re-encode as \(label)"
        case .uhd: "Enlarge to 4K with sharp pixels, for a better picture on YouTube. Makes a big file"
        }
    }
}

/// Re-encodes (part of) a clip into H.264 or HEVC at a chosen quality, on the hardware encoder.
/// Audio is copied as-is.
enum ClipConverter {
    /// The slider's words, from the lowest setting up.
    static let qualityWords: [(Int, String)] = [
        (0, "much smaller file"),
        (25, "smaller file"),
        (45, "balanced"),
        (65, "high quality"),
        (85, "very high quality"),
        (100, "original"),
    ]

    static func word(for quality: Int, _ format: ExportFormat) -> String {
        // Next to a 4K file, the words about the original's size aren't true.
        format == .uhd ? "\(quality)%" : qualityWords.last { quality >= $0.0 }?.1 ?? qualityWords[0].1
    }

    /// Slider 0–99 → the encoder's constant-quality setting. The bottom is kept above 0, where hardware
    /// encoders fall apart. 100 ("original") is handled separately: see `convert`.
    static func encoderQuality(_ slider: Int) -> Double {
        0.15 + 0.85 * Double(min(max(slider, 0), 100)) / 100
    }

    /// Writes `range` of `source` to `dest` in `format` at `quality` (0–100). `progress` gets 0…1 on the main actor.
    /// At 100 ("original"): a clip already in `format` is copied without re-encoding (exactly the original
    /// quality), and anything else is re-encoded at the original's bitrate (about the same size).
    /// With `bitrate` (bits per second), `quality` is ignored: the video is encoded at that average bitrate and
    /// scaled down when it's too low for the clip's size (for fitting a size limit, see ClipSharer).
    /// `audio`: which sound tracks to keep (indexes; nil keeps every one, with their names).
    /// `inputs`: keys and clicks to draw on the video.
    /// `picture`: a video of just `range`, starting at 0, to use instead of the clip's own (F0eBlur).
    static func convert(_ source: URL, range: CMTimeRange, format: ExportFormat, quality: Int, to dest: URL,
                        bitrate: Int? = nil, audio: [Int]? = nil, inputs: InputOverlay? = nil, picture: URL? = nil, sound: URL? = nil, progress: @escaping @MainActor (Double) -> Void) async throws {
        guard let codec = format.codecType else { throw AppError("Nothing to convert to.") }
        let asset = AVURLAsset(url: source)
        guard let own = try await asset.loadTracks(withMediaType: .video).first else {
            throw AppError("This clip has no video.")
        }
        let film = picture.map { AVURLAsset(url: $0) }
        guard let vTrack = try await film?.loadTracks(withMediaType: .video).first ?? (film == nil ? own : nil) else {
            throw AppError("The blurred clip has no video.")
        }
        let heard = sound.map { AVURLAsset(url: $0) } ?? asset
        let allAudio = try await heard.loadTracks(withMediaType: .audio)
        let aTracks = audio.map { keep in keep.compactMap { allAudio.indices.contains($0) ? allAudio[$0] : nil } } ?? allAudio
        let names = await SoundTracks.names(of: source)
        let kept = audio ?? Array(allAudio.indices)
        let natural = try await vTrack.load(.naturalSize)
        let transform = try await vTrack.load(.preferredTransform)
        let fps = try await vTrack.load(.nominalFrameRate)
        let sourceBitrate = try await own.load(.estimatedDataRate)

        let large = format == .uhd ? try uhdSize(natural) : nil
        if large == nil, quality >= 100, bitrate == nil, audio == nil, inputs == nil, picture == nil {
            let subtype = try await vTrack.load(.formatDescriptions).first.map { CMFormatDescriptionGetMediaSubType($0) }
            let same = switch codec {
            case .h264: subtype == kCMVideoCodecType_H264
            case .hevc: subtype == kCMVideoCodecType_HEVC || subtype == kCMVideoCodecType_HEVCWithAlpha
            default: false
            }
            if same { // already this format: copy it, like Trim with Original
                try await ClipTrimmer.trim(source, range: range, to: dest)
                Task { @MainActor in progress(1) }
                return
            }
        }

        let tmp = dest.deletingLastPathComponent().appendingPathComponent(".converting-\(UUID().uuidString).mp4")
        defer { try? FileManager.default.removeItem(at: tmp) }

        let reader = try AVAssetReader(asset: heard)
        reader.timeRange = range
        let filmReader = try film.map { try AVAssetReader(asset: $0) }
        let vReader = filmReader ?? reader
        let writer = try AVAssetWriter(outputURL: tmp, fileType: .mp4)
        writer.shouldOptimizeForNetworkUse = true

        // Video: decode to YUV, re-encode on the hardware encoder.
        let size = large ?? bitrate.map { outputSize(natural, bitrate: $0, fps: Double(fps)) } ?? natural
        var readSettings: [String: Any] = [
            kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
        ]
        if size != natural, large == nil { // the decoder scales it down
            readSettings[kCVPixelBufferWidthKey as String] = Int(size.width)
            readSettings[kCVPixelBufferHeightKey as String] = Int(size.height)
        }
        let vOut = AVAssetReaderTrackOutput(track: vTrack, outputSettings: readSettings)
        vOut.alwaysCopiesSampleData = false
        guard vReader.canAdd(vOut) else { throw AppError("Can't read the video.") }
        vReader.add(vOut)
        var compression: [String: Any] = [
            AVVideoMaxKeyFrameIntervalDurationKey: 2,
            AVVideoAllowFrameReorderingKey: true, // B-frames: smaller files, fine for a finished clip
        ]
        if let bitrate {
            compression[AVVideoAverageBitRateKey] = bitrate
        } else if large != nil {
            compression[AVVideoAverageBitRateKey] = uhdBitrate(Double(sourceBitrate) * size.width * size.height / (natural.width * natural.height), quality: quality)
        } else if quality >= 100, sourceBitrate > 0 {
            compression[AVVideoAverageBitRateKey] = Int(sourceBitrate) // match the original
        } else {
            compression[AVVideoQualityKey] = encoderQuality(min(quality, 99))
        }
        if fps > 0 { compression[AVVideoExpectedSourceFrameRateKey] = fps }
        if codec == .h264 { compression[AVVideoProfileLevelKey] = AVVideoProfileLevelH264HighAutoLevel }
        let vIn = AVAssetWriterInput(mediaType: .video, outputSettings: [
            AVVideoCodecKey: codec,
            AVVideoWidthKey: Int(size.width),
            AVVideoHeightKey: Int(size.height),
            AVVideoCompressionPropertiesKey: compression,
        ])
        vIn.transform = transform
        vIn.expectsMediaDataInRealTime = false
        guard writer.canAdd(vIn) else { throw AppError("Can't write \(format.label) at this size.") }
        writer.add(vIn)

        // Audio: copied as-is (already AAC), with the tracks' names; only the first plays by default.
        var jobs: [(AVAssetReaderOutput, AVAssetWriterInput, Bool)] = [(vOut, vIn, true)]
        var audioInputs: [AVAssetWriterInput] = []
        for (n, track) in aTracks.enumerated() {
            let out = AVAssetReaderTrackOutput(track: track, outputSettings: nil)
            out.alwaysCopiesSampleData = false
            let hint = try await track.load(.formatDescriptions).first
            let input = AVAssetWriterInput(mediaType: .audio, outputSettings: nil, sourceFormatHint: hint)
            input.expectsMediaDataInRealTime = false
            if kept.indices.contains(n), names.indices.contains(kept[n]) { input.metadata = SoundTracks.metadata(name: names[kept[n]]) }
            guard reader.canAdd(out), writer.canAdd(input) else { continue }
            reader.add(out)
            writer.add(input)
            audioInputs.append(input)
            jobs.append((out, input, false))
        }
        SoundTracks.group(audioInputs, in: writer)

        guard filmReader?.startReading() != false, jobs.count == 1 && film != nil || reader.startReading() else {
            throw reader.error ?? filmReader?.error ?? AppError("Couldn't read the clip.")
        }
        guard writer.startWriting() else { throw writer.error ?? AppError("Couldn't start writing.") }
        writer.startSession(atSourceTime: range.start)

        let total = max(range.duration.seconds, 0.001), start = range.start.seconds
        let painter = inputs.map(InputPainter.init), enlarger = large.map(Enlarger.init)
        let stopped = OSAllocatedUnfairLock(initialState: false)
        await withTaskCancellationHandler {
            await withCheckedContinuation { (done: CheckedContinuation<Void, Never>) in
                let group = DispatchGroup()
                for (i, job) in jobs.enumerated() {
                    let (output, input, isVideo) = job
                    var finished = false
                    var lastReport = 0.0
                    group.enter()
                    input.requestMediaDataWhenReady(on: DispatchQueue(label: "rewind.convert.\(i)")) {
                        guard !finished else { return }
                        while input.isReadyForMoreMediaData {
                            var next = output.copyNextSampleBuffer()
                            if isVideo, film != nil { next = next?.moved(by: range.start) }
                            if isVideo, let enlarger, let s = next, let frame = s.imageBuffer {
                                next = enlarger.enlarge(frame).flatMap { s.with(image: $0) }
                            }
                            if isVideo, let painter, let s = next, let frame = s.imageBuffer {
                                next = painter.paint(frame, at: s.presentationTimeStamp.seconds).flatMap { s.with(image: $0) }
                            }
                            guard let sample = next, !stopped.withLock({ $0 }), writer.status == .writing, input.append(sample) else {
                                finished = true
                                input.markAsFinished()
                                group.leave()
                                return
                            }
                            if isVideo {
                                let p = min(max((sample.presentationTimeStamp.seconds - start) / total, 0), 1)
                                if p - lastReport >= 0.01 { lastReport = p; Task { @MainActor in progress(p) } }
                            }
                        }
                    }
                }
                group.notify(queue: .global()) { done.resume() }
            }
        } onCancel: { stopped.withLock { $0 = true } }

        if Task.isCancelled { writer.cancelWriting(); throw CancellationError() }
        for r in [reader, vReader] where r.status == .failed { writer.cancelWriting(); throw r.error ?? AppError("Reading the clip failed.") }
        await writer.finishWriting()
        guard writer.status == .completed else { throw writer.error ?? AppError("Writing the new file failed.") }
        try Task.checkCancellation()
        try FileManager.default.moveItem(at: tmp, to: dest)
        Task { @MainActor in progress(1) } // don't wait for the main thread
    }

    /// The clip's shape with a short side of 2160 pixels.
    static func uhdSize(_ natural: CGSize) throws -> CGSize {
        let short = min(natural.width, natural.height)
        guard short < 2160 else { throw AppError("This clip is already 4K or larger.") }
        func side(_ n: CGFloat) -> CGFloat { (n * 2160 / short / 2).rounded() * 2 }
        return CGSize(width: side(natural.width), height: side(natural.height))
    }

    /// `bitrate` at 100, down to 12% of it at 0, like the Windows app's TargetBitrate. The encoder's own quality setting
    /// loses fine detail in 4K at 65 and needs over 600 Mbps at 99.
    static func uhdBitrate(_ bitrate: Double, quality: Int) -> Int {
        Int(min(max(bitrate * 0.12 * pow(1 / 0.12, Double(min(max(quality, 0), 100)) / 100), 300_000), 200_000_000))
    }

    /// The clip's size, or smaller (1440p, 1080p, 720p, 480p) while `bitrate` is under about 0.04 bits per pixel
    /// per frame, below which H.264 turns to blocks. Even numbers, same shape.
    static func outputSize(_ natural: CGSize, bitrate: Int, fps: Double) -> CGSize {
        var w = natural.width, h = natural.height
        let f = fps > 0 ? fps : 60
        for target in [1440.0, 1080, 720, 480] where min(w, h) > target && Double(bitrate) / (w * h * f) < 0.04 {
            let s = target / min(w, h)
            w = (w * s / 2).rounded() * 2
            h = (h * s / 2).rounded() * 2
        }
        return CGSize(width: w, height: h)
    }
}

/// Makes video frames larger by repeating pixels, so they stay sharp. (The Windows app's Nv12Copier does the same.)
final class Enlarger {
    private let width, height: Int
    private var pool: CVPixelBufferPool?

    init(_ size: CGSize) { (width, height) = (Int(size.width), Int(size.height)) }

    func enlarge(_ frame: CVPixelBuffer) -> CVPixelBuffer? {
        if pool == nil {
            CVPixelBufferPoolCreate(nil, nil, [
                kCVPixelBufferPixelFormatTypeKey: CVPixelBufferGetPixelFormatType(frame),
                kCVPixelBufferWidthKey: width, kCVPixelBufferHeightKey: height, kCVPixelBufferIOSurfacePropertiesKey: [:],
            ] as CFDictionary, &pool)
        }
        var made: CVPixelBuffer?
        guard let pool, CVPixelBufferPoolCreatePixelBuffer(nil, pool, &made) == kCVReturnSuccess, let out = made else { return nil }
        CVBufferPropagateAttachments(frame, out)
        CVPixelBufferLockBaseAddress(frame, .readOnly)
        CVPixelBufferLockBaseAddress(out, [])
        defer { CVPixelBufferUnlockBaseAddress(out, []); CVPixelBufferUnlockBaseAddress(frame, .readOnly) }
        // Brightness is one byte a pixel; color two, at half the size.
        Self.plane(0, UInt8.self, frame, out)
        Self.plane(1, UInt16.self, frame, out)
        return out
    }

    private static func plane<T>(_ n: Int, _: T.Type, _ frame: CVPixelBuffer, _ out: CVPixelBuffer) {
        guard let from = CVPixelBufferGetBaseAddressOfPlane(frame, n), let to = CVPixelBufferGetBaseAddressOfPlane(out, n) else { return }
        let w = CVPixelBufferGetWidthOfPlane(frame, n), h = CVPixelBufferGetHeightOfPlane(frame, n), rowFrom = CVPixelBufferGetBytesPerRowOfPlane(frame, n)
        let width = CVPixelBufferGetWidthOfPlane(out, n), height = CVPixelBufferGetHeightOfPlane(out, n), rowTo = CVPixelBufferGetBytesPerRowOfPlane(out, n)
        let columns = (0..<width).map { (2 * $0 + 1) * w / (2 * width) }
        var last = -1
        columns.withUnsafeBufferPointer { columns in
            for y in 0..<height {
                let source = (2 * y + 1) * h / (2 * height), row = to + y * rowTo
                if source == last { memcpy(row, row - rowTo, width * MemoryLayout<T>.stride); continue }
                last = source
                let a = (from + source * rowFrom).assumingMemoryBound(to: T.self), b = row.assumingMemoryBound(to: T.self)
                for x in 0..<width { b[x] = a[columns[x]] }
            }
        }
    }
}

extension CMSampleBuffer {
    /// The same picture, `time` later.
    func moved(by time: CMTime) -> CMSampleBuffer? {
        var timing = CMSampleTimingInfo(duration: duration, presentationTimeStamp: presentationTimeStamp + time, decodeTimeStamp: .invalid)
        var out: CMSampleBuffer?
        CMSampleBufferCreateCopyWithNewTiming(allocator: nil, sampleBuffer: self, sampleTimingEntryCount: 1, sampleTimingArray: &timing, sampleBufferOut: &out)
        return out
    }

    /// The same moment with another picture.
    func with(image: CVPixelBuffer) -> CMSampleBuffer? {
        var timing = CMSampleTimingInfo(duration: duration, presentationTimeStamp: presentationTimeStamp, decodeTimeStamp: .invalid)
        var format: CMFormatDescription?, out: CMSampleBuffer?
        CMVideoFormatDescriptionCreateForImageBuffer(allocator: nil, imageBuffer: image, formatDescriptionOut: &format)
        guard let format else { return nil }
        CMSampleBufferCreateReadyWithImageBuffer(allocator: nil, imageBuffer: image, formatDescription: format, sampleTiming: &timing, sampleBufferOut: &out)
        return out
    }
}
