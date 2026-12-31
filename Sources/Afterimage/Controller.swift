import Foundation
import AppKit
import SwiftUI
import ScreenCaptureKit

/// App state + capture lifecycle. Capture runs only while Instant Replay or a recording needs it.
@MainActor
final class Controller: ObservableObject {
    static let shared = Controller()

    @Published private(set) var replayActive = false
    @Published private(set) var recording = false
    @Published private(set) var recordingStart: Date?
    @Published private(set) var isCapturing = false
    /// The game a recording in progress is from (ClipTags).
    private var recordingGame: String?
    @Published private(set) var captureInfo = ""
    /// Replays and recordings still being written or mixed (quitting, updating and uninstalling wait for these).
    private(set) var savesInFlight = 0

    let settings = Settings.shared
    let router = MediaRouter()
    private let engine = CaptureEngine()
    private var runningSignature: CaptureSignature?
    private var opChain: Task<Void, Never>?
    private var retargetWork: DispatchWorkItem?
    private var workspaceObservers: [NSObjectProtocol] = []

    init() {
        let router = self.router
        engine.onVideo = { router.video($0) }
        engine.onAudio = { router.audio($0, $1) }
        engine.onStop = { error in Task { @MainActor in Controller.shared.captureDied(error) } }
        router.replay.duration = Double(settings.replaySeconds)
        router.replay.onDriveProblem = { why in
            Log.info("long replay: " + why)
            Task { @MainActor in
                Toast.show("Long replays are paused", "\(why). The last \(formatDuration(Double(Settings.shared.replaySeconds))) can still be saved.",
                           icon: "externaldrive.fill.badge.exclamationmark", tint: .orange, duration: 8)
                Controller.shared.saveBookmarks()
            }
        }
        router.replay.onBookmarkLeaving = { b in Task { @MainActor in Controller.shared.save(b.footage, game: b.game) } }

        // Retarget when the chosen app opens or quits.
        let nc = NSWorkspace.shared.notificationCenter
        for name in [NSWorkspace.didLaunchApplicationNotification, NSWorkspace.didTerminateApplicationNotification] {
            workspaceObservers.append(nc.addObserver(forName: name, object: nil, queue: .main) { note in
                guard let app = note.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication else { return }
                let key = AppTarget.key(for: app)
                MainActor.assumeIsolated {
                    let c = Controller.shared
                    if name == NSWorkspace.didTerminateApplicationNotification { c.appClosed(app) }
                    guard !c.settings.captureAppID.isEmpty, key == c.settings.captureAppID else { return }
                    // Give a launching app a moment to open its window.
                    c.scheduleRetarget(after: name == NSWorkspace.didLaunchApplicationNotification ? 3 : 0.5)
                }
            })
        }
        workspaceObservers.append(nc.addObserver(forName: NSWorkspace.didActivateApplicationNotification, object: nil, queue: .main) { note in
            guard let app = note.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication else { return }
            MainActor.assumeIsolated { Controller.shared.appCameForward(app) }
        })
    }

    // MARK: The game in front

    /// Clips saved since each game opened, for the session recap.
    private var session: [String: [URL]] = [:]

    private func appCameForward(_ app: NSRunningApplication) {
        let key = AppTarget.key(for: app)
        if settings.gameSettings[key] != nil, settings.activeGame != key { settings.activeGame = key }
        updateInputs()
        updateLongReplay()
    }

    private var frontTimer: Timer?

    /// Whether long replays have seen a game since Instant Replay came on, and when that was.
    private var sawGame = false
    private var replaySince = Date()

    /// Tells the buffer whether replays may go to the drive, and which game is in front.
    private func updateLongReplay() {
        let on = settings.longReplay && (replayActive || replayRetry != nil) // what's kept survives the wait to try again
        if !on { saveBookmarks() }
        router.replay.long = on ? LongReplay(limit: Int64(settings.longReplayGB) * 1_000_000_000) : nil
        let front = NSWorkspace.shared.frontmostApplication
        let game: String? = !on ? nil : settings.longReplayEverything ? "" : InputRecorder.isGameForLongReplay(front) ? AppTarget.gameName(front?.localizedName) ?? "" : nil
        if game?.isEmpty == false, !sawGame { sawGame = true; Log.info("long replay: a game is in front") }
        router.replay.setInGame(game, at: InputRecorder.now)
        // An app can go in and out of fullscreen without another one coming forward.
        let poll = on && !settings.longReplayEverything && settings.fullscreenAppsAreGames
        if poll, frontTimer == nil {
            frontTimer = Timer.scheduledTimer(withTimeInterval: 2, repeats: true) { _ in MainActor.assumeIsolated { Controller.shared.updateLongReplay() } }
        } else if !poll {
            frontTimer?.invalidate()
            frontTimer = nil
        }
    }

    private func appClosed(_ app: NSRunningApplication) {
        if AppTarget.key(for: app) == settings.activeGame { settings.activeGame = "" }
        guard let name = AppTarget.gameName(app.localizedName), let urls = session.removeValue(forKey: name), settings.sessionRecap else { return }
        // Renamed, deleted or moved since: already dealt with.
        let clips = urls.filter { FileManager.default.fileExists(atPath: $0.path) }.reversed().map { url in
            ClipItem(url: url, date: (try? url.resourceValues(forKeys: [.creationDateKey]).creationDate) ?? Date())
        }
        guard !clips.isEmpty else { return }
        let open = { OverlayState.shared.settings = nil; OverlayState.shared.recap = Recap(game: name, clips: clips); OverlayController.shared.show() }
        Toast.show("\(name) session", "You saved \(clips.count) clip\(clips.count == 1 ? "" : "s"). Keep or delete them?",
                   icon: "film.stack", tint: Theme.accent, duration: 12, button: ("Review", open), onClick: open)
    }

    /// Runs the key recorder only when it's wanted, and has it look only while a game is in front.
    func updateInputs() {
        let r = InputRecorder.shared
        guard settings.recordInputs, isCapturing else { r.stop(); return }
        r.keys = settings.inputKeys
        r.keep(seconds: settings.longReplay ? 86_400 : Double(settings.replaySeconds), since: recordingClock)
        r.watching = !OverlayController.shared.isVisible && InputRecorder.isGame(NSWorkspace.shared.frontmostApplication)
        r.start()
    }
    /// When the recording in progress started, on the capture clock.
    private var recordingClock: Double?

    /// Notes what a saved clip is from.
    /// `span`: its first and last frame, on the capture clock.
    private func tag(_ url: URL, game: String?, inputs: InputTrack?, span: (start: Double, end: Double)? = nil) {
        ClipTags.set(url, .game, game)
        if let span {
            let clock = Date().timeIntervalSince1970 - InputRecorder.now
            ClipTags.set(url, .span, ClipSpan(start: Int64((clock + span.start) * 1000), end: Int64((clock + span.end) * 1000)).text)
        }
        if let inputs { ClipTags.set(url, .inputs, inputs.text) }
        if let game { session[game, default: []].append(url) }
    }

    private func scheduleRetarget(after delay: Double) {
        retargetWork?.cancel()
        let work = DispatchWorkItem { [weak self] in self?.settingsChanged() }
        retargetWork = work
        DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: work)
    }

    // MARK: Actions

    func perform(_ action: HotkeyAction) {
        switch action {
        case .toggleOverlay: OverlayController.shared.toggle()
        case .gallery: OverlayController.shared.toggleGallery()
        case .settings: OverlayController.shared.toggleSettings()
        case .saveReplay: saveReplay()
        case .toggleReplay: toggleReplay()
        case .toggleRecording: toggleRecording()
        case .screenshot: screenshot()
        }
    }

    func toggleReplay() { replayActive ? stopReplay() : startReplay() }
    func toggleRecording() { recording ? stopRecording() : startRecording() }

    func startReplay() {
        guard !replayActive else { return }
        replayRetries = 0
        endSession()
        sawGame = false
        replaySince = Date()
        beginReplay()
    }

    private func beginReplay() {
        replayRetry?.cancel()
        replayRetry = nil
        router.replay.duration = Double(settings.replaySeconds)
        router.bufferReplay = true
        replayActive = true
        updateLongReplay()
        reconcile { [weak self] ok in
            guard let self, ok, self.replayActive else { return }
            let what = self.engine.capturedApp.map { "\($0) · " } ?? ""
            let hint = self.settings.hotkeyHint(.saveReplay, "to save")
            Toast.show("Instant Replay is on",
                       "\(what)Keeping the last \(formatDuration(Double(self.settings.replaySeconds)))\(hint.isEmpty ? "" : " · " + hint)",
                       icon: "arrow.counterclockwise.circle.fill", tint: Theme.accent)
        }
    }

    func stopReplay() {
        guard replayActive else { return }
        router.bufferReplay = false
        let saving = endSession(), on = Date().timeIntervalSince(replaySince)
        replayActive = false
        updateLongReplay()
        let more = on > Double(settings.replaySeconds) + 15
        Toast.show("Instant Replay is off", Self.sessionNote(saving: saving, longReplays: settings.longReplay, game: sawGame || settings.longReplayEverything, more: more),
                   icon: "arrow.counterclockwise.circle", tint: .gray, duration: more ? 8 : 3.5)
        Log.info("instant replay off after \(Int(on))s: long replays \(settings.longReplay ? "on" : "off"), keeping \(settings.longReplayEverything ? "everything" : sawGame ? "games, saw one" : "games, saw none"), saving \(Int(saving))s")
        reconcile()
    }

    /// What the notice says when Instant Replay goes off. `more`: it was on for longer than a replay is.
    nonisolated static func sessionNote(saving: Double, longReplays: Bool, game: Bool, more: Bool) -> String? {
        if !longReplays { return more ? "The whole session wasn't kept. To save it next time, turn on Long replays in Settings." : nil }
        if more && !game {
            return (saving > 0 ? "Saving the last \(formatDuration(saving)). " : "") + "The rest wasn't kept, as no game was seen. In Settings, set Keep to Everything on screen."
        }
        return saving > 0 ? "Saving the \(formatDuration(saving)) it recorded. You can keep playing." : nil
    }

    /// The replays saved since Instant Replay came on, on the capture clock.
    private var savedReplays = ClipMarks([])
    /// And which games they were in.
    private var savedGames = ClipGames()

    /// Instant Replay is over. With long replays on, all it kept is saved, with the replays saved along the way highlighted.
    /// Returns how many seconds that is.
    @discardableResult private func endSession() -> Double {
        defer { router.replay.clear(); savedReplays = ClipMarks([]); savedGames = ClipGames() }
        guard router.replay.long != nil else { return 0 }
        let parts = router.replay.stretches().filter { $0.end - $0.start > 5 }
        let copies: Int64 = settings.mixMicrophone && settings.microphone ? 2 : 1 // mixing it in writes the file a second time
        var room = (LiveRecorder.freeSpace(settings.outputDirectory.appendingPathComponent("x")) ?? .max / 4) - LiveRecorder.reserve
        // Bookmarks are what matters most, so they're clips of their own when the session may be cut short.
        if parts.reduce(0, { $0 + $1.bytes }) * copies > room { room -= saveBookmarks() * copies }
        var saved = 0.0, whole = 0.0
        for part in parts { // newest first, as those matter most when there isn't room for all
            let length = part.end - part.start, need = part.bytes * copies
            whole += length
            // The bitrate varies, so a part that's cut to fit gets a little less than its share.
            let fits = need <= room ? length : part.isCurrent ? length * Double(max(room, 0)) / Double(need) * 0.9 : 0
            guard fits > 5 else { continue }
            save(fits < length ? router.replay.snapshot(seconds: fits) : router.replay.snapshot(of: part), game: part.isCurrent ? nil : part.game, session: true)
            room -= need
            saved += fits
        }
        if saved == 0 { saveBookmarks() } // too short for a session
        if saved < whole {
            Toast.show("Not enough room for the whole session", "Saving the newest \(formatDuration(saved)) of \(formatDuration(whole)).",
                       icon: "externaldrive.fill.badge.exclamationmark", tint: .orange, duration: 8)
        }
        return saved
    }

    func saveReplay() {
        guard replayActive else {
            let hint = settings.hotkeyHint(.toggleReplay, "to turn it on")
            Toast.show("Instant Replay is off", hint.isEmpty ? "Turn it on from the overlay or the menu bar." : "Press " + hint,
                       icon: "exclamationmark.triangle.fill", tint: .orange)
            return
        }
        if let b = router.replay.bookmark() {
            savedReplays.parts.append(Int64(b.start * 1000)..<Int64(b.end * 1000))
            savedGames.add(currentGame(), from: b.start, to: b.end)
            Toast.show("Bookmarked", "The last \(formatDuration(b.end - b.start)). It's highlighted in the clip you get when Instant Replay goes off.",
                       icon: "bookmark.fill", tint: Theme.accent)
            return
        }
        let snap = router.replay.snapshot()
        if !snap.isEmpty {
            savedReplays.parts.append(Int64(snap.start.seconds * 1000)..<Int64(snap.end.seconds * 1000))
            savedGames.add(currentGame(), from: snap.start.seconds, to: snap.end.seconds)
        }
        save(snap)
    }

    /// Saves what was bookmarked as clips, for when the session it's in won't be saved. Returns how many bytes that is, at most.
    @discardableResult private func saveBookmarks() -> Int64 {
        router.replay.takeBookmarks().reduce(0) { sum, b in
            save(b.footage, game: b.game)
            return sum + b.footage.older.reduce(0) { $0 + $1.bytes } + b.footage.video.reduce(0) { $0 + Int64($1.size) }
        }
    }

    /// A longer part of a long replay, from the "Save more" menu.
    struct LongerSave: Identifiable {
        let title: String
        let seconds: Double
        var stretch: ReplayBuffer.Stretch?
        var id: String { title }
    }

    /// What can be saved beyond the usual replay: longer lengths of the current footage, then earlier parts, newest first.
    func longerSaves() -> [LongerSave] {
        guard replayActive, settings.longReplay else { return [] }
        let all = router.replay.stretches()
        let size = { (b: Double) in ByteCountFormatter.string(fromByteCount: Int64(b), countStyle: .file) }
        var out: [LongerSave] = []
        if let now = all.first(where: \.isCurrent), now.end - now.start > Double(settings.replaySeconds) + 5 {
            let whole = now.end - now.start
            for s in [300.0, 600, 1200, 1800, 3600, 7200, 14_400] where s > Double(settings.replaySeconds) && s < whole {
                let length = s < 3600 ? "\(Int(s / 60)) minutes" : s == 3600 ? "hour" : "\(Int(s / 3600)) hours"
                out.append(LongerSave(title: "Last \(length) · \(size(Double(now.bytes) * s / whole))", seconds: s))
            }
            out.append(LongerSave(title: "All of the last \(formatDuration(whole)) · \(size(Double(now.bytes)))", seconds: .infinity))
        }
        let f = DateFormatter()
        f.dateStyle = .none
        f.timeStyle = .short
        let clock = { (t: Double) in f.string(from: Date(timeIntervalSinceNow: t - InputRecorder.now)) }
        for part in all where !part.isCurrent && part.end - part.start > 5 {
            let name = part.game.isEmpty ? "" : part.game + ", "
            out.append(LongerSave(title: "\(name)\(clock(part.start)) to \(clock(part.end)) · \(formatDuration(part.end - part.start)) · \(size(Double(part.bytes)))",
                                  seconds: part.end - part.start, stretch: part))
        }
        return out
    }

    func save(_ longer: LongerSave) {
        if let part = longer.stretch { save(router.replay.snapshot(of: part), game: part.game) }
        else { save(router.replay.snapshot(seconds: longer.seconds)) }
    }

    /// `from`: the game it's from, when that isn't the one in front. `session`: it's what Instant Replay kept until it went off.
    private func save(_ snap: ReplaySnapshot, game from: String? = nil, session: Bool = false) {
        guard !snap.isEmpty else {
            Toast.show("Nothing to save yet", "The replay buffer is still empty.", icon: "hourglass", tint: .orange)
            return
        }
        var games = ClipGames()
        if session {
            for c in snap.older { games.add(c.game, from: c.start.seconds, to: c.end.seconds) }
            for p in savedGames.parts { games.add(p.name, from: Double(p.time.lowerBound) / 1000, to: Double(p.time.upperBound) / 1000) }
            games = games.part(from: snap.start.seconds, to: snap.end.seconds)
        }
        // By the time a session ends, the game may not be in front any more.
        let game = games.most() ?? from.map { $0.isEmpty ? nil : $0 } ?? currentGame()
        guard let url = makeOutputURL(prefix: session ? "Session" : namePrefix("Replay"), ext: "mp4", folder: session ? ClipFolders.sessions : ClipFolders.name(for: game)) else { return }
        let mix = settings.mixMicrophone
        let bytes = snap.older.reduce(0) { $0 + $1.bytes }
        // Mixing the microphone in writes the file a second time.
        if bytes > 0, let free = LiveRecorder.freeSpace(url), free < bytes * (mix && settings.microphone ? 2 : 1) + LiveRecorder.reserve {
            Toast.show("Not enough room to save that", "It needs about \(ByteCountFormatter.string(fromByteCount: bytes, countStyle: .file)). Make some room, or save a shorter one.",
                       icon: "externaldrive.fill.badge.exclamationmark", tint: .orange, duration: 8)
            return
        }
        if bytes > 1_000_000_000, !session {
            Toast.show("Saving \(formatDuration(snap.seconds))", "This can take a minute. You can keep playing.", icon: "hourglass", tint: Theme.accent)
        }
        let inputs = settings.recordInputs ? InputRecorder.shared.track(from: snap.start.seconds, to: snap.end.seconds) : nil
        let span = (start: snap.start.seconds, end: snap.end.seconds)
        let marks = session ? savedReplays.part(from: span.start, to: span.end) : nil
        savesInFlight += 1
        ClipWriter.write(snap, to: url) { result in
            Task { @MainActor in
                defer { Controller.shared.savesInFlight -= 1 }
                switch result {
                case .success(let length):
                    await Controller.mixDown(url, enabled: mix)
                    Controller.shared.tag(url, game: game, inputs: inputs, span: span)
                    ClipTags.set(url, .marks, marks?.text)
                    ClipTags.set(url, .games, games.text)
                    ClipLibrary.shared.refreshIfShown()
                    Toast.show(session ? "Session saved" : "Replay saved", "\(formatDuration(length)) · \(url.lastPathComponent)",
                               icon: "checkmark.circle.fill", tint: Theme.accent, duration: 5,
                               button: ("Copy", { ClipSharer.shared.copy(url) })) { OverlayController.shared.show(preview: url) }
                case .failure(let error):
                    Toast.error("Couldn't save replay", error)
                }
            }
        }
    }

    func startRecording() {
        guard !recording else { return }
        let game = currentGame()
        guard let url = makeOutputURL(prefix: namePrefix("Recording"), ext: "mp4", folder: ClipFolders.name(for: game)) else { return }
        if let free = LiveRecorder.freeSpace(url), free < LiveRecorder.reserve {
            Toast.show("The drive is almost full", "Make some room before recording.", icon: "externaldrive.fill.badge.exclamationmark", tint: .orange, duration: 6)
            return
        }
        var tracks: Set<AudioTrack> = []
        if settings.systemAudio { tracks.insert(.system) }
        if settings.microphone { tracks.insert(.mic) }
        tracks.formUnion(engine.appTracks) // apps heard right now get tracks of their own
        let rec = LiveRecorder(url: url, tracks: tracks, knownFormats: router.audioFormats, soundName: engine.soundName)
        let engine = self.engine
        rec.requestKeyframe = { engine.forceKeyframe() }
        rec.onProblem = { [weak rec] why in
            Task { @MainActor in
                let c = Controller.shared
                if let rec, c.router.recorder === rec { c.stopRecording(because: why) }
            }
        }
        router.recorder = rec
        recordingGame = game
        recording = true
        recordingStart = Date()
        recordingClock = InputRecorder.now
        updateInputs()
        engine.forceKeyframe()
        reconcile { [weak self] ok in
            guard let self, ok, self.recording else { return }
            self.engine.forceKeyframe()
            let hint = self.settings.hotkeyHint(.toggleRecording, "to stop")
            Toast.show("Recording started", hint.isEmpty ? nil : hint,
                       icon: "record.circle.fill", tint: Theme.record)
        }
    }

    /// `because`: why it's stopping by itself.
    func stopRecording(because: String? = nil) {
        guard recording, let rec = router.recorder else { return }
        router.recorder = nil
        recording = false
        recordingStart = nil
        let mix = settings.mixMicrophone
        let game = recordingGame
        let inputs = settings.recordInputs ? rec.span.flatMap { InputRecorder.shared.track(from: $0.start, to: $0.end) } : nil
        recordingClock = nil
        updateInputs()
        savesInFlight += 1
        rec.finish { result in
            Task { @MainActor in
                defer { Controller.shared.savesInFlight -= 1 }
                switch result {
                case .success(let length):
                    await Controller.mixDown(rec.url, enabled: mix)
                    Controller.shared.tag(rec.url, game: game, inputs: inputs, span: rec.span)
                    ClipLibrary.shared.refreshIfShown()
                    if let because { Log.info("recording stopped by itself: " + because) }
                    if rec.dropped > 0 { Log.info("recording left out \(rec.dropped) frames the drive couldn't keep up with") }
                    let note = because.map { "\($0), so recording stopped · " } ?? (rec.dropped > 0 ? "The drive couldn't keep up, so parts skip · " : "")
                    Toast.show("Recording saved", "\(note)\(formatDuration(length)) · \(rec.url.lastPathComponent)",
                               icon: note.isEmpty ? "checkmark.circle.fill" : "exclamationmark.triangle.fill",
                               tint: note.isEmpty ? Theme.accent : .orange, duration: note.isEmpty ? 5 : 10,
                               button: ("Copy", { ClipSharer.shared.copy(rec.url) })) { OverlayController.shared.show(preview: rec.url) }
                case .failure(let error):
                    Toast.error("Recording failed", error)
                }
            }
        }
        reconcile() // stops capture if replay is off, or applies settings that changed mid-recording
    }

    /// Stops a recording and waits until everything being saved is on the drive, bookmarks too.
    func finishSaves() async {
        saveBookmarks()
        if recording { stopRecording() }
        for _ in 0..<600 where savesInFlight > 0 { try? await Task.sleep(for: .milliseconds(200)) } // 2 minutes at most
    }

    /// Folds the mic into the clip's own sound when that setting is on (the mic keeps a track of its own too).
    /// Keeps the tracks separate if it fails.
    static func mixDown(_ url: URL, enabled: Bool) async {
        guard enabled else { return }
        do {
            try await SoundTracks.mixMic(url)
        } catch {
            Log.error("mixing the mic in", error)
            Toast.show("Kept separate audio tracks", "Mixing failed: \(error.localizedDescription)",
                       icon: "exclamationmark.triangle.fill", tint: .orange)
            try? await Task.sleep(for: .seconds(2))
        }
    }

    func screenshot() {
        let game = currentGame()
        guard let url = makeOutputURL(prefix: namePrefix("Screenshot"), ext: "png", folder: ClipFolders.name(for: game)) else { return }
        let displayID = settings.displayID, cursor = settings.showCursor, appID = settings.captureAppID
        Task {
            do {
                try await CaptureEngine.screenshot(displayID: displayID, appID: appID, showCursor: cursor, to: url)
                tag(url, game: game, inputs: nil)
                ClipLibrary.shared.refreshIfShown()
                Toast.show("Screenshot saved", url.lastPathComponent, icon: "camera.fill", tint: Theme.screenshot,
                           button: ("Copy", { ClipSharer.shared.copy(url) })) { OverlayController.shared.show(preview: url) }
            } catch {
                Toast.error("Screenshot failed", error)
            }
        }
    }

    func openClipsFolder() {
        try? FileManager.default.createDirectory(at: settings.outputDirectory, withIntermediateDirectories: true)
        NSWorkspace.shared.open(settings.outputDirectory)
    }

    func settingsChanged() {
        router.replay.duration = Double(settings.replaySeconds)
        if cleanupSig != lastCleanupSig { lastCleanupSig = cleanupSig; cleanUpOldClips() }
        let backupSig = settings.backupFavorites ? settings.backupFolder?.path ?? "" : ""
        if backupSig != lastBackupSig { lastBackupSig = backupSig; Backup.run() }
        if isCapturing, runningSignature != settings.captureSignature { reconcile() }
        updateInputs()
        updateLongReplay()
        PhoneServer.shared.update()
    }

    // MARK: Auto-cleanup

    private var lastCleanupSig = ""
    private var cleanupSig: String {
        let s = settings
        return s.autoCleanup || s.deleteSessions ? "\(s.autoCleanup ? s.cleanupDays : 0)|\(s.deleteSessions ? s.sessionDays : 0)|\(s.outputDirectory.path)" : ""
    }
    private var cleanupTimer: Timer?

    /// Checks now, then every hour while Afterimage runs.
    private var lastBackupSig = ""

    func startCleanupSchedule() {
        lastBackupSig = settings.backupFavorites ? settings.backupFolder?.path ?? "" : ""
        Backup.run()
        lastCleanupSig = cleanupSig
        cleanUpOldClips()
        cleanupTimer?.invalidate()
        cleanupTimer = Timer.scheduledTimer(withTimeInterval: 3600, repeats: true) { _ in
            MainActor.assumeIsolated { Controller.shared.cleanUpOldClips() }
        }
    }

    func cleanUpOldClips() {
        guard settings.autoCleanup || settings.deleteSessions else { return }
        let dir = settings.outputDirectory, prefixes = settings.appPrefixes, forGood = settings.deleteForGood
        let days = settings.autoCleanup ? settings.cleanupDays : nil, sessionDays = settings.deleteSessions ? settings.sessionDays : nil
        let keep = Set(ClipQueue.shared.jobs.map(\.source) + (router.recorder.map { [$0.url] } ?? []))
        Task.detached(priority: .utility) {
            let r = Cleanup.runAll(in: dir, olderThan: days, sessions: sessionDays, forGood: forGood, keep: keep, appPrefixes: prefixes)
            guard r.count > 0 else { return }
            await MainActor.run {
                let size = ByteCountFormatter.string(fromByteCount: r.bytes, countStyle: .file)
                let files = "\(r.count) old \(r.count == 1 ? "clip" : "clips")"
                Toast.show(forGood ? "Deleted \(files)" : "Moved \(files) to the Trash", forGood ? "\(size) freed" : "\(size), freed when you empty it",
                           icon: "trash.fill", tint: .gray)
            }
        }
    }

    var bufferedSeconds: Double { router.replay.bufferedSeconds }
    var hasBookmarks: Bool { router.replay.hasBookmarks }

    // MARK: Capture lifecycle

    /// Serially brings capture in line with what's wanted (replay and/or recording) and the current settings.
    private func reconcile(_ completion: ((Bool) -> Void)? = nil) {
        let prev = opChain
        opChain = Task {
            await prev?.value
            let ok = await reconcileNow()
            completion?(ok)
        }
    }

    private func reconcileNow() async -> Bool {
        let want = replayActive || recording
        let sig = settings.captureSignature
        if !want {
            if isCapturing { await engine.stop(); markStopped() }
            return true
        }
        if isCapturing {
            // Don't restart mid-recording; changed settings apply once it stops.
            if sig == runningSignature || recording { return true }
            let previous = runningSignature
            await engine.stop()
            markStopped()
            router.replay.interrupt()
            if previous?.appRunning == sig.appRunning || sig.appID.isEmpty {
                Toast.show("Capture settings updated", "The replay buffer was restarted.", icon: "gearshape.fill", tint: Theme.accent)
            }
        }
        do {
            try await engine.start(sig)
            router.replay.soundName = engine.soundName
            isCapturing = true
            captureStarted = Date()
            runningSignature = sig
            captureInfo = engine.info
            Log.info("capturing: " + captureInfo)
            announceTarget(sig)
            updateInputs()
            return true
        } catch {
            // Trying again after capture stopped by itself: only the last failure is worth a notice.
            let again = replayActive && !recording && (1..<Self.retryDelays.count).contains(replayRetries)
            Log.error("start capture", error)
            if !again { reportStartError(error) }
            failAll()
            if again { retryReplay() } else { endSession() }
            return false
        }
    }

    /// Says what's being captured when an app was chosen, and retries if its window wasn't up yet.
    private func announceTarget(_ sig: CaptureSignature) {
        guard !sig.appID.isEmpty else { return }
        let name = sig.appName.isEmpty ? "The chosen app" : sig.appName
        if let app = engine.capturedApp {
            retargetAttempts = 0
            Toast.show("Capturing \(app)", "Only \(app)'s windows and sound are recorded.",
                       icon: "app.badge.checkmark", tint: Theme.accent)
        } else if sig.appRunning {
            // Running but no window on screen yet: try again shortly.
            scheduleRetargetForce()
        } else {
            Toast.show("\(name) isn't running", "Capturing the whole display until it opens.",
                       icon: "display", tint: .orange)
        }
    }

    private var retargetAttempts = 0
    private func scheduleRetargetForce() {
        guard retargetAttempts < 10 else { retargetAttempts = 0; return }
        retargetAttempts += 1
        retargetWork?.cancel()
        let work = DispatchWorkItem { [weak self] in
            guard let self, self.isCapturing, !self.recording, self.engine.capturedApp == nil else { return }
            self.runningSignature = nil // forces a restart on the next reconcile
            self.reconcile()
        }
        retargetWork = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 3, execute: work)
    }

    private func markStopped() {
        router.resetAudioFormats()
        isCapturing = false
        runningSignature = nil
        captureInfo = ""
        updateInputs()
    }

    private func captureDied(_ error: Error) {
        let wasReplaying = replayActive
        markStopped()
        Toast.error("Capture stopped", error)
        failAll()
        let ns = error as NSError
        guard wasReplaying, !(ns.domain == SCStreamErrorDomain && ns.code == SCStreamError.userStopped.rawValue) else { endSession(); return }
        if Date().timeIntervalSince(captureStarted) > 60 { replayRetries = 0 }
        retryReplay()
    }

    private static let retryDelays = [3.0, 10, 30, 60, 120]
    private var captureStarted = Date.distantPast
    private var replayRetries = 0
    private var replayRetry: DispatchWorkItem?

    /// Turns Instant Replay back on after capture stopped by itself (a display went away, the Mac slept).
    private func retryReplay() {
        guard replayRetries < Self.retryDelays.count else { replayRetry = nil; endSession(); return }
        let work = DispatchWorkItem { [weak self] in
            guard let self, !self.replayActive else { return }
            self.beginReplay()
        }
        replayRetry = work
        DispatchQueue.main.asyncAfter(deadline: .now() + Self.retryDelays[replayRetries], execute: work)
        replayRetries += 1
    }

    private func failAll() {
        router.bufferReplay = false
        router.replay.interrupt()
        replayActive = false
        if recording { stopRecording() }
    }

    private func reportStartError(_ error: Error) {
        let ns = error as NSError
        if ns.domain == SCStreamErrorDomain && ns.code == SCStreamError.userDeclined.rawValue || !CGPreflightScreenCaptureAccess() {
            Toast.show("Screen Recording permission needed",
                       "Click to open System Settings, allow Afterimage, then try again.",
                       icon: "lock.fill", tint: .orange, duration: 8) {
                NSWorkspace.shared.open(URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")!)
            }
        } else {
            Toast.error("Couldn't start capture", error)
        }
    }

    /// "Roblox" while capturing just that app, otherwise the usual "Replay" / "Recording" / "Screenshot".
    /// The game a clip being saved now is from: the captured app, or with a whole display captured, the app
    /// in front (you're playing it; the overlay never takes that over). Nil for Finder and the like.
    private func currentGame() -> String? {
        if let app = engine.capturedApp { return app }
        guard let front = NSWorkspace.shared.frontmostApplication,
              front.processIdentifier != ProcessInfo.processInfo.processIdentifier,
              !["com.apple.finder", "com.apple.dock", "com.apple.loginwindow"].contains(front.bundleIdentifier ?? "") else { return nil }
        return AppTarget.gameName(front.localizedName)
    }

    private func namePrefix(_ fallback: String) -> String {
        let app: String?
        if isCapturing {
            app = engine.capturedApp // nil when it fell back to the whole display
        } else if !settings.captureAppID.isEmpty, AppTarget.isRunning(settings.captureAppID), !settings.captureAppName.isEmpty {
            app = settings.captureAppName // capture is about to start on it
        } else {
            app = nil
        }
        return app.flatMap { settings.clipPrefix(forApp: $0) } ?? fallback
    }

    /// `folder`: which one in the clips folder (see ClipFolders).
    private func makeOutputURL(prefix: String, ext: String, folder: String?) -> URL? {
        let dir: URL
        do {
            dir = try ClipFolders.make(folder, in: settings.outputDirectory)
        } catch {
            Toast.error("Can't write to \(settings.outputDirectory.path)", error)
            return nil
        }
        let base = "\(prefix) \(Cleanup.stamp(Date()))"
        var url = dir.appendingPathComponent("\(base).\(ext)")
        var n = 2
        while FileManager.default.fileExists(atPath: url.path) || givenNames.contains(url.path) {
            url = dir.appendingPathComponent("\(base) (\(n)).\(ext)"); n += 1
        }
        givenNames.insert(url.path)
        return url
    }
    /// Names already given out: a clip that's still being saved has no file under its name yet.
    private var givenNames: Set<String> = []
}

func formatDuration(_ s: Double) -> String {
    let t = Int(s.rounded())
    if t < 60 { return "\(t)s" }
    return t < 3600 ? String(format: "%d:%02d", t / 60, t % 60) : String(format: "%d:%02d:%02d", t / 3600, t / 60 % 60, t % 60)
}

@MainActor func reveal(_ url: URL) {
    NSWorkspace.shared.activateFileViewerSelecting([url])
}

/// The app that "Open" plays clips in.
enum MediaPlayer {
    /// Every app that says it can open an MP4.
    static var apps: [URL] { NSWorkspace.shared.urlsForApplications(toOpen: .mpeg4Movie) }
    static func id(_ app: URL) -> String { Bundle(url: app)?.bundleIdentifier ?? app.path }
    static func name(_ app: URL) -> String { app.deletingPathExtension().lastPathComponent }
    /// The picked one, or the Mac's own choice when none is picked or it's gone.
    static func app(for id: String) -> URL? { apps.first { self.id($0) == id } ?? NSWorkspace.shared.urlForApplication(toOpen: .mpeg4Movie) }

    @MainActor static func open(_ clip: URL) {
        guard let app = app(for: Settings.shared.mediaPlayer) else {
            Toast.show("No media player found", "Install one that opens MP4 files.", icon: "exclamationmark.triangle.fill", tint: .orange)
            return
        }
        NSWorkspace.shared.open([clip], withApplicationAt: app, configuration: NSWorkspace.OpenConfiguration()) { _, error in
            guard let error else { return }
            Task { @MainActor in Toast.error("Couldn't open the clip in \(name(app))", error) }
        }
    }
}
