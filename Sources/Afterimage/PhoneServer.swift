import AppKit
import AVFoundation
import CoreImage
import Network

/// Phone access (Settings → Add-ons): a small web page of your clips for a phone on the same Wi-Fi. Its address holds
/// a random key, and it only ever sends files the gallery would list. All it can change is adding trimmed copies.
@MainActor
final class PhoneServer: ObservableObject {
    static let shared = PhoneServer()
    nonisolated static let port: UInt16 = 47_821
    @Published private(set) var address: String?
    @Published private(set) var problem: String?
    private var listener: NWListener?

    /// Brings the server in line with the settings. `restart` drops phones using an old key.
    func update(restart: Bool = false) {
        let s = Settings.shared
        if !s.phoneAccess || restart {
            listener?.cancel()
            listener = nil
            address = nil
            problem = nil
        }
        guard s.phoneAccess else { return }
        guard let ip = Self.localIP() else { address = nil; problem = "Connect this Mac to your Wi-Fi first."; return }
        address = "http://\(ip):\(Self.port)/\(s.phoneKey)/"
        guard listener == nil else { return }
        do {
            let options = NWParameters.tcp
            options.allowLocalEndpointReuse = true
            let l = try NWListener(using: options, on: NWEndpoint.Port(rawValue: Self.port)!)
            let key = s.phoneKey, folder = { MainActor.assumeIsolated { (Settings.shared.outputDirectory, Settings.shared.appPrefixes) } }
            l.newConnectionHandler = { connection in
                let (dir, prefixes) = folder()
                PhoneConnection(connection, site: PhoneSite(key: key, dir: dir, prefixes: prefixes)).start()
            }
            l.stateUpdateHandler = { state in
                guard case .failed(let error) = state else { return }
                MainActor.assumeIsolated {
                    let me = PhoneServer.shared
                    me.listener = nil
                    me.address = nil
                    me.problem = "Couldn't start: \(error.localizedDescription)"
                }
            }
            l.start(queue: .main)
            listener = l
        } catch {
            address = nil
            problem = "Couldn't start: \(error.localizedDescription)"
        }
    }

    static func newKey() -> String {
        var bytes = [UInt8](repeating: 0, count: 16)
        guard SecRandomCopyBytes(kSecRandomDefault, bytes.count, &bytes) == errSecSuccess else { return UUID().uuidString }
        return bytes.map { String(format: "%02x", $0) }.joined()
    }

    static func qrCode(_ text: String) -> NSImage? {
        guard let filter = CIFilter(name: "CIQRCodeGenerator", parameters: ["inputMessage": Data(text.utf8), "inputCorrectionLevel": "M"]),
              let image = filter.outputImage?.transformed(by: .init(scaleX: 8, y: 8)),
              let cg = CIContext().createCGImage(image, from: image.extent) else { return nil }
        return NSImage(cgImage: cg, size: .zero)
    }

    /// This Mac's address on the local network (Wi-Fi or cable).
    private static func localIP() -> String? {
        var list: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&list) == 0 else { return nil }
        defer { freeifaddrs(list) }
        var found: [String: String] = [:]
        var next = list
        while let i = next?.pointee {
            next = i.ifa_next
            guard let addr = i.ifa_addr, addr.pointee.sa_family == UInt8(AF_INET), i.ifa_flags & UInt32(IFF_UP | IFF_RUNNING) != 0 else { continue }
            var host = [CChar](repeating: 0, count: Int(NI_MAXHOST))
            guard getnameinfo(addr, socklen_t(addr.pointee.sa_len), &host, socklen_t(host.count), nil, 0, NI_NUMERICHOST) == 0 else { continue }
            let ip = String(cString: host), name = String(cString: i.ifa_name)
            if name.hasPrefix("en"), !ip.hasPrefix("169.254.") { found[name] = ip }
        }
        return found.sorted { $0.key.localizedStandardCompare($1.key) == .orderedAscending }.first?.value
    }
}

/// What a phone is having saved. It goes on when the phone locks or leaves, and the page asks how far it is.
@MainActor
final class PhoneSave {
    /// The latest one, kept once it's done so the phone can still hear how it went.
    private(set) static var now: PhoneSave?
    let id = UUID().uuidString, canStop: Bool
    private let doing: String
    private var progress = 0.0, file: String?, listed = false, problem: String?
    private var queued: UUID?
    var done: Bool { file != nil || problem != nil }

    init(_ source: URL, range: CMTimeRange, _ export: ClipExport, in dir: URL, isListed: @escaping (String) -> Bool) {
        canStop = export.canStop
        doing = export.doing ?? "Saving"
        Self.now = self
        let save: ClipQueue.Work = { [self] progress in
            do {
                try Task.checkCancellation()
                let dest = try await export.save(source, range: range) { self.progress = $0; progress($0) }.url
                let name = PhoneSite.name(of: dest, in: dir)
                listed = isListed(name.addingPercentEncoding(withAllowedCharacters: .alphanumerics) ?? "")
                file = name
                ClipLibrary.shared.refreshIfShown()
            } catch {
                if Task.isCancelled { problem = "Stopped. Nothing was saved."; return }
                Log.error("trim from a phone", error)
                problem = "Couldn't save the clip: \(error.localizedDescription)"
            }
        }
        if export.doing == nil { Task { await save { _ in } } } else { queued = ClipQueue.shared.add(source, doing: doing, canStop: canStop, save) }
    }

    func stop() { if let queued { ClipQueue.shared.stop(queued) } }

    /// `listed`: the new file is in the gallery, so the page can show it.
    var state: Data {
        struct State: Encodable { let id, doing: String; let progress: Double; let canStop, listed: Bool; let file, problem: String? }
        let doing = queued.map(ClipQueue.shared.isWaiting) == true ? "Waiting for another clip" : doing
        return (try? JSONEncoder().encode(State(id: id, doing: doing, progress: progress, canStop: canStop, listed: listed, file: file, problem: problem))) ?? Data()
    }
}

/// What the phone page can ask for. No networking in here, so the self-test can call it.
struct PhoneSite: Sendable {
    let key: String, dir: URL, prefixes: [String]

    enum Answer {
        case data(Data, type: String)
        case file(URL, type: String, download: Bool)
        case problem(String)
        case missing
    }

    /// "/key/page/name?query", or nil when the key is wrong.
    private func read(_ target: String) -> (path: [String], query: String?)? {
        let parts = target.split(separator: "?", maxSplits: 1, omittingEmptySubsequences: false)
        let path = parts[0].split(separator: "/", omittingEmptySubsequences: false).map(String.init)
        guard path.count >= 3, path[0].isEmpty, same(path[1], key) else { return nil }
        return (path, parts.count > 1 ? String(parts[1]) : nil)
    }

    func answer(_ target: String) -> Answer {
        guard let (path, query) = read(target) else { return .missing }
        switch (path[2], path.count) {
        case ("", 3): return Self.page.map { .data($0, type: "text/html; charset=utf-8") } ?? .missing
        case ("clips", 3): return .data(list(), type: "application/json")
        case ("thumb", 4): return clip(path[3]).flatMap(Self.thumb).map { .data($0, type: "image/jpeg") } ?? .missing
        case ("clip", 4):
            guard let url = clip(path[3]) else { return .missing }
            let type = ["png": "image/png", "mov": "video/quicktime"][url.pathExtension.lowercased()] ?? "video/mp4"
            return .file(url, type: type, download: query == "download")
        default: return .missing
        }
    }

    /// What needs the app itself, and can take a moment: "options/name" and "saving/id" to look, "trim/name" and "stop/id"
    /// to do something. nil: `answer` has it.
    @MainActor
    func act(_ target: String, post: Bool) async -> Answer? {
        guard let (path, query) = read(target), ["options", "saving", "trim", "stop"].contains(path[2]) else { return post ? .missing : nil }
        guard path.count == 4, post == ["trim", "stop"].contains(path[2]) else { return .missing }
        if ["saving", "stop"].contains(path[2]) {
            guard let job = PhoneSave.now, job.id == path[3] else { return .missing }
            if post, job.canStop { job.stop() }
            return .data(job.state, type: "application/json")
        }
        guard let source = clip(path[3]), source.pathExtension.lowercased() != "png" else { return .missing }
        let offer = await ExportOffer.of(source)
        return post ? await trim(source, query ?? "", offer) : .data(options(offer), type: "application/json")
    }

    /// The same choices as Trim's in the overlay, starting out the same.
    @MainActor
    private func options(_ offer: ExportOffer) -> Data {
        struct Format: Encodable { let id, label, about: String }
        struct Tool: Encodable { let id, label, about: String; let most: Double?; let sound: Bool }
        struct Sound: Encodable { let track: Int; let name: String; let on: Bool }
        struct Blur: Encodable { let ready, on: Bool; let presets: [String]; let now: String }
        struct Word: Encodable { let at: Int; let word: String }
        struct Options: Encodable { let formats: [Format]; let addons: [Tool]; let format: String; let addon: String?; let quality: Int; let words: [Word]; let sounds: [Sound]; let keys: Bool; let blur: Blur? }
        let p = ClipPreview.shared, s = Settings.shared
        let all = Options(
            formats: offer.formats.map { Format(id: $0.rawValue, label: $0.label, about: $0 == .uhd ? $0.about + "." : "") },
            addons: offer.addons.map { Tool(id: $0.id, label: $0.label, about: $0.description, most: $0.maxSeconds, sound: $0.input == "sound") },
            format: offer.formats.contains(p.exportFormat) ? p.exportFormat.rawValue : ExportFormat.original.rawValue,
            addon: p.saveWith?.id, quality: p.exportQuality, words: ClipConverter.qualityWords.map { Word(at: $0.0, word: $0.1) },
            sounds: offer.sounds.map { Sound(track: $0.track, name: $0.name, on: $0.on) }, keys: offer.inputs != nil,
            blur: offer.blur.isEmpty ? nil : Blur(ready: offer.blurInstalled, on: p.addBlur, presets: offer.blur.map(\.name), now: s.blurNow.name))
        return (try? JSONEncoder().encode(all)) ?? Data("{}".utf8)
    }

    /// POST /key/trim/name?from=1.5&to=9 and what to save it as: starts saving that part (in seconds) as a new file.
    @MainActor
    private func trim(_ source: URL, _ query: String, _ offer: ExportOffer) async -> Answer {
        let asked = Dictionary((URLComponents(string: "?" + query)?.queryItems ?? []).map { ($0.name, $0.value ?? "") }) { a, _ in a }
        func seconds(_ name: String) -> Double? { asked[name].flatMap(Double.init).flatMap { $0.isFinite && $0 >= 0 ? $0 : nil } }
        guard let from = seconds("from"), let to = seconds("to"), to - from >= 0.1 else { return .problem("Choose a part to keep first.") }
        guard let export = ClipExport(asked: asked, offer: offer) else { return .problem("The computer doesn't have that option any more. Go back and open the clip again.") }
        guard let length = try? await AVURLAsset(url: source).load(.duration).seconds else { return .problem("This clip can't be read.") }
        let end = min(to, length)
        guard end - from >= 0.1 else { return .problem("That part is past the end of the clip.") }
        // One at a time, however often a phone asks.
        guard PhoneSave.now?.done != false, !ClipPreview.shared.isSavingTrim else { return .problem("Another clip is still being saved. Try again in a moment.") }
        let time = { (t: Double) in CMTime(seconds: t, preferredTimescale: 60000) }
        return .data(PhoneSave(source, range: CMTimeRange(start: time(from), end: time(end)), export, in: dir, isListed: { PhoneSite(key: key, dir: dir, prefixes: prefixes + Settings.shared.appPrefixes).clip($0) != nil }).state, type: "application/json")
    }

    /// Compares every character, so timing doesn't give the key away.
    private func same(_ a: String, _ b: String) -> Bool {
        let a = Array(a.utf8), b = Array(b.utf8)
        return a.count == b.count && zip(a, b).reduce(0) { $0 | ($1.0 ^ $1.1) } == 0
    }

    /// "Minecraft/Replay ….mp4": a clip's name and which folder in the clips folder it's in.
    static func name(of clip: URL, in dir: URL) -> String {
        let folder = clip.deletingLastPathComponent()
        return (folder.standardizedFileURL.path == dir.standardizedFileURL.path ? "" : folder.lastPathComponent + "/") + clip.lastPathComponent
    }

    /// A file the gallery would list, by that name. Never anything outside the clips folder.
    private func clip(_ encoded: String) -> URL? {
        guard let parts = encoded.removingPercentEncoding?.split(separator: "/", omittingEmptySubsequences: false).map(String.init),
              parts.count <= 2, let name = parts.last, parts.allSatisfy({ !$0.isEmpty && !$0.hasPrefix(".") && !$0.contains("\0") }) else { return nil }
        let folder = parts.count == 2 ? dir.appendingPathComponent(parts[0]) : dir, url = folder.appendingPathComponent(name)
        guard parts.count == 1 || ClipFolders.isOurs(folder), Cleanup.isOwnFile(name, appPrefixes: prefixes) || ClipTags.get(url, .kind) != nil,
              (try? url.resourceValues(forKeys: [.isRegularFileKey]))?.isRegularFile == true else { return nil }
        return url
    }

    private func list() -> Data {
        /// `copy`: made from another clip. `marks`: its bookmarks, as start and end in seconds.
        struct Row: Encodable { let file, name: String; let game: String?; let date: Double; let bytes: Int; let video, favorite, copy: Bool; let seconds: Double?; let marks: [[Double]] }
        let rows = ClipLibrary.recent(in: dir, excluding: nil, appPrefixes: prefixes, limit: .max).items.map { c in
            let span = ClipTags.get(c.url, .span).flatMap(ClipSpan.init), marks = ClipTags.get(c.url, .marks).flatMap(ClipMarks.init)?.parts ?? []
            return Row(file: Self.name(of: c.url, in: dir), name: c.displayName, game: c.game, date: c.date.timeIntervalSince1970,
                bytes: Int(ClipSharer.fileSize(c.url)), video: c.isVideo, favorite: c.isFavorite,
                copy: span?.isCopy == true, seconds: span.map { Double($0.end - $0.start) / 1000 }, marks: marks.map { [Double($0.lowerBound) / 1000, Double($0.upperBound) / 1000] })
        }
        return (try? JSONEncoder().encode(rows)) ?? Data("[]".utf8)
    }

    private static let page = Bundle.main.url(forResource: "phone", withExtension: "html").flatMap { try? Data(contentsOf: $0) }
    private static let thumbs = NSCache<NSURL, NSData>()

    private static func thumb(_ url: URL) -> Data? {
        if let done = thumbs.object(forKey: url as NSURL) { return done as Data }
        let image: CGImage?
        if url.pathExtension.lowercased() == "png" {
            image = CGImageSourceCreateWithURL(url as CFURL, nil).flatMap {
                CGImageSourceCreateThumbnailAtIndex($0, 0, [kCGImageSourceCreateThumbnailFromImageAlways: true, kCGImageSourceThumbnailMaxPixelSize: 480] as CFDictionary)
            }
        } else {
            let gen = AVAssetImageGenerator(asset: AVURLAsset(url: url))
            gen.maximumSize = CGSize(width: 480, height: 480)
            gen.requestedTimeToleranceAfter = CMTime(seconds: 1, preferredTimescale: 600)
            image = try? gen.copyCGImage(at: CMTime(value: 1, timescale: 2), actualTime: nil)
        }
        guard let image, let jpeg = NSBitmapImageRep(cgImage: image).representation(using: .jpeg, properties: [.compressionFactor: 0.7]) else { return nil }
        thumbs.setObject(jpeg as NSData, forKey: url as NSURL)
        return jpeg
    }
}

/// One request and its answer; the connection closes after it.
private final class PhoneConnection: @unchecked Sendable {
    private static let queue = DispatchQueue(label: "rewind.phone", attributes: .concurrent)
    private let connection: NWConnection, site: PhoneSite
    private var head = Data()

    init(_ connection: NWConnection, site: PhoneSite) { self.connection = connection; self.site = site }

    func start() {
        connection.start(queue: Self.queue)
        Self.queue.asyncAfter(deadline: .now() + 10) { [weak self] in // still hasn't asked for anything: give up
            guard let self, !self.asked else { return }
            self.connection.cancel()
        }
        read()
    }
    private var asked = false

    private func read() {
        connection.receive(minimumIncompleteLength: 1, maximumLength: 8192) { [self] data, _, done, error in
            if let data { head.append(data) }
            if let end = head.range(of: Data("\r\n\r\n".utf8)) {
                asked = true
                respond(String(decoding: head[..<end.lowerBound], as: UTF8.self))
            } else if done || error != nil || head.count > 16_384 { connection.cancel() } else { read() }
        }
    }

    private func respond(_ request: String) {
        let lines = request.components(separatedBy: "\r\n"), first = lines[0].split(separator: " ")
        guard first.count == 3, ["GET", "HEAD", "POST"].contains(first[0]) else { return finish("405 Method Not Allowed", [:], Data()) }
        let target = String(first[1])
        // Only a POST changes anything, so nothing is saved by a phone loading a link ahead of time.
        Task { send(await site.act(target, post: first[0] == "POST") ?? site.answer(target), lines, bodyless: first[0] == "HEAD") }
    }

    private func send(_ answer: PhoneSite.Answer, _ lines: [String], bodyless: Bool) {
        switch answer {
        case .missing: finish("404 Not Found", [:], Data())
        case .problem(let text): finish("409 Conflict", ["Content-Type": "text/plain; charset=utf-8"], Data(text.utf8))
        case .data(let data, let type): finish("200 OK", ["Content-Type": type, "Content-Length": "\(data.count)"], bodyless ? Data() : data)
        case .file(let url, let type, let download):
            guard let file = try? FileHandle(forReadingFrom: url), let size = try? file.seekToEnd() else { return finish("404 Not Found", [:], Data()) }
            var headers = ["Content-Type": type, "Accept-Ranges": "bytes"]
            if download { headers["Content-Disposition"] = "attachment" }
            let asked = lines.first { $0.lowercased().hasPrefix("range:") }.map { String($0.dropFirst(6)).trimmingCharacters(in: .whitespaces) }
            let range = asked.flatMap { Self.range($0, size: size) }
            if asked != nil, range == nil { return finish("416 Range Not Satisfiable", ["Content-Range": "bytes */\(size)"], Data()) }
            let part = range ?? 0..<size
            headers["Content-Length"] = "\(part.count)"
            if range != nil { headers["Content-Range"] = "bytes \(part.lowerBound)-\(part.upperBound - 1)/\(size)" }
            let head = Self.head(range == nil ? "200 OK" : "206 Partial Content", headers)
            try? file.seek(toOffset: part.lowerBound)
            connection.send(content: head, completion: .contentProcessed { [self] error in
                if error != nil || bodyless { connection.cancel() } else { send(file, left: part.count) }
            })
        }
    }

    /// "bytes=100-199", "bytes=100-" or "bytes=-100".
    static func range(_ text: String, size: UInt64) -> Range<UInt64>? {
        guard text.hasPrefix("bytes="), !text.contains(","), size > 0 else { return nil }
        let p = text.dropFirst(6).split(separator: "-", maxSplits: 1, omittingEmptySubsequences: false)
        guard p.count == 2 else { return nil }
        if p[0].isEmpty { return UInt64(p[1]).flatMap { $0 > 0 ? size - min($0, size)..<size : nil } }
        guard let from = UInt64(p[0]), from < size else { return nil }
        if p[1].isEmpty { return from..<size }
        return UInt64(p[1]).flatMap { $0 >= from ? from..<min($0, size - 1) + 1 : nil }
    }

    /// Half a megabyte at a time, as fast as the phone takes it.
    private func send(_ file: FileHandle, left: Int) {
        guard left > 0, let chunk = try? file.read(upToCount: min(left, 524_288)), !chunk.isEmpty else {
            connection.send(content: nil, contentContext: .finalMessage, isComplete: true, completion: .contentProcessed { [self] _ in connection.cancel() })
            return
        }
        connection.send(content: chunk, completion: .contentProcessed { [self] error in
            if error == nil { send(file, left: left - chunk.count) } else { connection.cancel() }
        })
    }

    private static func head(_ status: String, _ headers: [String: String]) -> Data {
        Data(("HTTP/1.1 \(status)\r\n" + headers.map { "\($0.key): \($0.value)\r\n" }.joined()
              + "Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n").utf8)
    }

    private func finish(_ status: String, _ headers: [String: String], _ body: Data) {
        var headers = headers
        if headers["Content-Length"] == nil { headers["Content-Length"] = "\(body.count)" }
        connection.send(content: Self.head(status, headers) + body, contentContext: .finalMessage, isComplete: true,
                        completion: .contentProcessed { [self] _ in connection.cancel() })
    }
}
