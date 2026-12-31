import AppKit
import Combine

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate, NSMenuDelegate {
    private var statusItem: NSStatusItem!
    private let controller = Controller.shared
    private let settings = Settings.shared
    private var cancellables = Set<AnyCancellable>()

    func applicationDidFinishLaunching(_ notification: Notification) {
        let version = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "?"
        Log.info("Afterimage \(version) starting on macOS \(ProcessInfo.processInfo.operatingSystemVersionString)")
        statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        let menu = NSMenu()
        menu.delegate = self
        statusItem.menu = menu
        updateIcon()

        controller.$replayActive.combineLatest(controller.$recording)
            .receive(on: RunLoop.main)
            .sink { [weak self] _ in self?.updateIcon() }
            .store(in: &cancellables)

        ClipQueue.shared.$jobs
            .receive(on: RunLoop.main)
            .map { _ in ClipQueue.shared.short }
            .removeDuplicates()
            .sink { [weak self] in self?.showQueue($0) }
            .store(in: &cancellables)

        AddonStore.shared.turnOffMissing()
        registerHotkeys(reportConflicts: true)
        settings.$hotkeys.dropFirst()
            .receive(on: RunLoop.main)
            .sink { [weak self] _ in self?.registerHotkeys(reportConflicts: true) }
            .store(in: &cancellables)

        settings.objectWillChange
            .debounce(for: .milliseconds(600), scheduler: RunLoop.main)
            .sink { [weak self] in self?.controller.settingsChanged() }
            .store(in: &cancellables)

        LongReplay.removeLeftovers()
        controller.startCleanupSchedule()
        PhoneServer.shared.update()
        if settings.checkForUpdates {
            // The update notice goes first: other launch notices wait for the check (8 s at most).
            Toast.hold(upTo: 8)
            Updater.shared.check(userInitiated: false)
        }

        if CommandLine.arguments.contains("--demo-toast") {
            DispatchQueue.main.asyncAfter(deadline: .now() + 4) {
                Toast.show("Replay saved", "2:00 · Replay 2026-11-13 at 21.04.11.mp4",
                           icon: "checkmark.circle.fill", tint: Theme.replay, duration: 30)
            }
        }
        if CommandLine.arguments.contains("--settings") {
            DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) { OverlayController.shared.showSettings() }
        }
        if CommandLine.arguments.contains("--overlay") {
            DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) { OverlayController.shared.show() }
        }
        if settings.welcome == Updater.shared.currentVersion || CommandLine.arguments.contains("--welcome") {
            WelcomeWindow.show { [weak self] in
                self?.settings.welcome = nil
                self?.begin()
            }
        } else { begin() }
    }

    private func begin() {
        if !CGPreflightScreenCaptureAccess() {
            CGRequestScreenCaptureAccess()
        }
        if settings.startReplayOnLaunch {
            controller.startReplay()
        } else {
            let hint = settings.hotkeyHint(.toggleOverlay, "opens the overlay")
            Toast.show("Afterimage is running", hint.isEmpty ? "Open the overlay from the menu bar." : hint,
                       icon: "record.circle", tint: Theme.accent)
        }
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        // A new version is only installed with nothing waiting, and its helper has started by now.
        if Updater.shared.state != .installing, !ClipQueue.shared.jobs.isEmpty, !confirmStopping() { return .terminateCancel }
        guard controller.recording || controller.savesInFlight > 0 || controller.hasBookmarks else { return .terminateNow }
        Toast.show("Finishing your clip", "Afterimage quits when it's saved.", icon: "hourglass", tint: Theme.accent, duration: 30)
        Task { await controller.finishSaves(); sender.reply(toApplicationShouldTerminate: true) }
        return .terminateLater
    }

    private func confirmStopping() -> Bool {
        let n = ClipQueue.shared.jobs.count
        OverlayController.shared.hide()
        let alert = NSAlert()
        alert.messageText = "Quit and stop \(n == 1 ? "the clip" : "\(n) clips") in the queue?"
        alert.informativeText = "\(n == 1 ? "It isn't" : "They aren't") blurred or converted yet, and the queue isn't kept. The original clips stay as they are."
        alert.addButton(withTitle: "Keep Going")
        alert.addButton(withTitle: "Quit")
        NSApp.activate(ignoringOtherApps: true)
        return alert.runModal() == .alertSecondButtonReturn
    }

    func applicationWillTerminate(_ notification: Notification) { LongReplay.removeLeftovers(); F0eBlur.stop(); AddonProgram.stop() }

    private func registerHotkeys(reportConflicts: Bool) {
        let bindings: [(Hotkey, () -> Void)] = HotkeyAction.allCases.map { action in
            (settings.hotkey(action), { [weak self] in self?.controller.perform(action) })
        }
        let failed = HotkeyManager.shared.register(bindings)
        if reportConflicts, !failed.isEmpty {
            Toast.show("Some hotkeys are taken", failed.map(\.display).joined(separator: ", ")
                       + " is already used by another app. Change it in Settings.",
                       icon: "keyboard", tint: .orange, duration: 6) { OverlayController.shared.showSettings(.hotkeys) }
        }
    }

    private func updateIcon() {
        statusItem?.button?.image = Self.menuBarIcon(recording: controller.recording, replay: controller.replayActive)
    }

    /// "42% +2" next to the icon while clips are blurred or converted.
    private func showQueue(_ text: String) {
        guard let button = statusItem.button else { return }
        statusItem.length = text.isEmpty ? NSStatusItem.squareLength : NSStatusItem.variableLength
        button.font = .monospacedDigitSystemFont(ofSize: NSFont.systemFontSize, weight: .regular)
        button.imagePosition = text.isEmpty ? .imageOnly : .imageLeading
        button.title = text
    }

    /// The hourglass: an outline when idle, solid with Instant Replay on, its right half red while recording.
    nonisolated static func menuBarIcon(recording: Bool, replay: Bool) -> NSImage {
        let solid = recording || replay
        let half = LogoMark.half(inset: solid ? 0 : 3).cgPath
        let image = NSImage(size: NSSize(width: 18, height: 18), flipped: true) { rect in
            guard let g = NSGraphicsContext.current?.cgContext else { return false }
            g.scaleBy(x: rect.width / 64, y: rect.height / 64)
            g.setLineWidth(6)
            let colors: [NSColor] = [.labelColor, recording ? .systemRed : .labelColor]
            for color in colors {
                color.set()
                g.addPath(half)
                g.drawPath(using: solid ? .fill : .stroke)
                g.concatenate(LogoMark.mirror)
            }
            return true
        }
        image.isTemplate = !recording
        image.accessibilityDescription = recording ? "Recording" : replay ? "Instant Replay on" : "Afterimage"
        return image
    }

    // MARK: Menu

    func menuNeedsUpdate(_ menu: NSMenu) {
        menu.removeAllItems()
        let status: String
        if controller.recording, let start = controller.recordingStart {
            status = "● Recording, \(formatDuration(Date().timeIntervalSince(start)))"
        } else if controller.replayActive {
            status = "Instant Replay on, \(formatDuration(controller.bufferedSeconds)) buffered"
        } else {
            status = "Idle"
        }
        let header = NSMenuItem(title: status, action: nil, keyEquivalent: "")
        header.isEnabled = false
        menu.addItem(header)
        menu.addItem(.separator())

        let queue = ClipQueue.shared
        if let first = queue.jobs.first {
            for line in queue.lines { menu.addItem(withTitle: line, action: nil, keyEquivalent: "").isEnabled = false }
            if first.canStop { menu.addItem(item("Stop This Clip", #selector(stopClip))) }
            if queue.jobs.count > 1 { menu.addItem(item("Stop All", #selector(stopQueue))) }
            menu.addItem(.separator())
        }

        add(menu, "Save Replay", .saveReplay, #selector(saveReplay)).isEnabled = controller.replayActive
        let longer = controller.longerSaves()
        if !longer.isEmpty {
            let more = NSMenuItem(title: "Save More", action: nil, keyEquivalent: "")
            more.submenu = NSMenu()
            for l in longer {
                let i = item(l.title, #selector(saveLonger))
                i.representedObject = l
                more.submenu?.addItem(i)
            }
            menu.addItem(more)
        }
        add(menu, controller.replayActive ? "Turn Off Instant Replay" : "Turn On Instant Replay", .toggleReplay, #selector(toggleReplay))
        add(menu, controller.recording ? "Stop Recording" : "Start Recording", .toggleRecording, #selector(toggleRecording))
        add(menu, "Take Screenshot", .screenshot, #selector(screenshot))
        menu.addItem(.separator())
        add(menu, "Show Overlay", .toggleOverlay, #selector(showOverlay))
        menu.addItem(item("Open Clips Folder", #selector(openFolder)))
        if settings.blur, BlurDownload.shared.installed { menu.addItem(item("Blur Clips…", #selector(blurClips))) }
        if AddonStore.shared.formats.count > 1 { menu.addItem(item("Convert MKV to MP4…", #selector(convertMkv))) } // the Clip converter add-on
        add(menu, "Settings…", .settings, #selector(openSettings))
        menu.addItem(.separator())
        menu.addItem(item("Quit Afterimage", #selector(quit), key: "q"))
    }

    @discardableResult
    private func add(_ menu: NSMenu, _ title: String, _ action: HotkeyAction, _ selector: Selector) -> NSMenuItem {
        let (key, mods) = settings.hotkey(action).menuKeyEquivalent
        let i = item(title, selector, key: key)
        i.keyEquivalentModifierMask = mods
        menu.addItem(i)
        return i
    }

    private func item(_ title: String, _ selector: Selector, key: String = "") -> NSMenuItem {
        let i = NSMenuItem(title: title, action: selector, keyEquivalent: key)
        i.target = self
        return i
    }

    @objc private func saveReplay() { controller.saveReplay() }
    @objc private func saveLonger(_ sender: NSMenuItem) { (sender.representedObject as? Controller.LongerSave).map(controller.save) }
    @objc private func stopClip() { ClipQueue.shared.jobs.first.map { ClipQueue.shared.stop($0.id) } }
    @objc private func stopQueue() { ClipQueue.shared.stopAll() }
    @objc private func blurClips() { ClipPreview.shared.blurClips() }
    @objc private func convertMkv() { MkvConverter.pick() }
    @objc private func toggleReplay() { controller.toggleReplay() }
    @objc private func toggleRecording() { controller.toggleRecording() }
    @objc private func screenshot() { controller.screenshot() }
    @objc private func showOverlay() { OverlayController.shared.show() }
    @objc private func openFolder() { controller.openClipsFolder() }
    @objc private func openSettings() { OverlayController.shared.showSettings() }
    @objc private func quit() { NSApp.terminate(nil) }
}
