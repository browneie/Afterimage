import AppKit
import SwiftUI

/// The first launch ever: how the overlay looks, what to record, replays, add-ons and shortcuts. Settings.welcome says when.
/// Closing it early keeps whatever was picked.
@MainActor
final class WelcomeWindow: NSObject, NSWindowDelegate {
    private static var shared: WelcomeWindow?
    private let window: NSWindow
    private let done: () -> Void

    static func show(done: @escaping () -> Void) {
        shared = WelcomeWindow(done: done)
        NSApp.activate(ignoringOtherApps: true)
        shared?.window.makeKeyAndOrderFront(nil)
    }

    private init(done: @escaping () -> Void) {
        self.done = done
        window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: WelcomeView.size.width, height: WelcomeView.size.height), styleMask: [.titled, .closable, .fullSizeContentView], backing: .buffered, defer: false)
        super.init()
        window.title = "Welcome to Afterimage"
        window.titleVisibility = .hidden
        window.titlebarAppearsTransparent = true
        window.isReleasedWhenClosed = false
        window.appearance = NSAppearance(named: .darkAqua)
        window.contentView = NSHostingView(rootView: WelcomeView { [weak self] in self?.window.close() })
        window.delegate = self
        window.center()
    }

    // Quitting doesn't close windows, so it comes back after that.
    func windowWillClose(_ notification: Notification) {
        WelcomeWindow.shared = nil
        done()
    }
}

struct WelcomeView: View {
    enum Step: CaseIterable {
        case importing, look, recording, replays, addons, hotkeys
        var title: String {
            switch self {
            case .importing: "Bring your settings along"
            case .look: "Pick your look"
            case .recording: "What gets recorded"
            case .replays: "How far back clips go"
            case .addons: "Add-ons"
            case .hotkeys: "Your shortcuts"
            }
        }
        var text: String {
            switch self {
            case .importing: "You already have a recorder set up. Afterimage can start with the same settings."
            case .look: "The overlay opens on top of your game. All of this is in Settings later too."
            case .recording: "The usual settings work well for most games."
            case .replays: "Instant Replay always remembers the last bit, so you can save it after something happens."
            case .addons: "Extras you can add now or later. Nothing is installed until you press the button."
            case .hotkeys: "They work in a game. Click one to change it."
            }
        }
    }

    static let size = CGSize(width: 720, height: 660)
    let recorders: [Recorder]
    let done: () -> Void
    @State private var step: Step
    @ObservedObject private var s = Settings.shared

    init(recorders: [Recorder] = Recorder.find(), start: Step? = nil, done: @escaping () -> Void) {
        self.recorders = recorders
        self.done = done
        _step = State(initialValue: start ?? (recorders.isEmpty ? .look : .importing))
    }

    private var steps: [Step] { Step.allCases.filter { $0 != .importing || !recorders.isEmpty } }

    var body: some View {
        let at = steps.firstIndex(of: step) ?? 0
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 14) {
                LogoTile(radius: 9).frame(width: 44, height: 44)
                VStack(alignment: .leading, spacing: 3) {
                    if at == 0 { Text("Welcome to Afterimage").font(.system(size: 12, weight: .semibold)).foregroundStyle(Theme.accent) }
                    Text(step.title).font(.system(size: 22, weight: .bold)).accessibilityAddTraits(.isHeader)
                    Text(step.text).font(.system(size: 13)).foregroundStyle(Theme.muted)
                }
            }
            .padding(.horizontal, 32).padding(.top, 40).padding(.bottom, 14)
            ScrollView { page.padding(.horizontal, 32).padding(.bottom, 12) }.scrollIndicatorsFlash(onAppear: true).id(step)
            HStack(spacing: 6) {
                ForEach(steps.indices, id: \.self) { i in
                    Capsule().fill(i == at ? Theme.accent : .white.opacity(0.16)).frame(width: i == at ? 18 : 6, height: 6)
                }
                .accessibilityHidden(true)
                Spacer()
                if at > 0 { button("Back", main: false) { step = steps[at - 1] } }
                if at < steps.count - 1 { button("Next", main: true) { step = steps[at + 1] } }
                else { button("Start Afterimage", main: true, action: done) }
            }
            .padding(.horizontal, 32).padding(.vertical, 18)
            .overlay(alignment: .top) { Rectangle().fill(Theme.line).frame(height: 1) }
        }
        .frame(width: Self.size.width, height: Self.size.height)
        .background(Color(hex: 0x1A1A19))
        .foregroundStyle(.white)
        .ignoresSafeArea()
        .environment(\.colorScheme, .dark)
        .environment(\.settingsStyle, .welcome)
    }

    private func button(_ title: String, main: Bool, action: @escaping () -> Void) -> some View {
        Button { withAnimation(.easeOut(duration: 0.15), action) } label: {
            Text(title).font(.system(size: 13, weight: .semibold)).padding(.horizontal, 18).padding(.vertical, 8)
                .background(RoundedRectangle(cornerRadius: 8).fill(main ? Theme.accent.opacity(0.35) : .white.opacity(0.06)))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .keyboardShortcut(main ? .defaultAction : nil)
    }

    @ViewBuilder private var page: some View {
        VStack(alignment: .leading, spacing: 0) {
            switch step {
            case .importing: ForEach(recorders) { RecorderCard(recorder: $0) }
            case .look:
                HStack(spacing: 10) { ForEach(OverlayLayout.allCases) { layout in LayoutCard(layout: layout, on: s.overlayLayout == layout) { s.overlayLayout = layout } } }
                    .padding(.vertical, 10)
                SettingsPageView(page: .overlay, brief: true)
            case .recording:
                SettingsPageView(page: .video, brief: true)
                SettingsPageView(page: .audio)
            case .replays: SettingsPageView(page: .replay)
            case .addons: SettingsPageView(page: .addons, brief: true)
            case .hotkeys: SettingsPageView(page: .hotkeys)
            }
        }
    }
}

/// A layout, drawn small.
private struct LayoutCard: View {
    let layout: OverlayLayout
    let on: Bool
    let action: () -> Void

    /// Its panels on a screen of 100 by 60: x, y, width, height and how bright. (The Windows app's Welcome.cs has the same ones.)
    static let panels: [OverlayLayout: [(CGFloat, CGFloat, CGFloat, CGFloat, Double)]] = [
        .classic: [(20, 5, 60, 14, 0.3), (20, 22, 60, 33, 0.2), (24, 26, 34, 25, 0.35)],
        .panes: [(8, 9, 28, 42, 0.3), (39, 9, 53, 29, 0.35), (39, 41, 16, 10, 0.25), (57.5, 41, 16, 10, 0.25), (76, 41, 16, 10, 0.25)],
        .console: [(10, 8, 80, 44, 0.2), (13, 12, 22, 36, 0.25), (39, 12, 47, 24, 0.35), (39, 40, 47, 8, 0.25)],
        .sidebar: [(62, 0, 38, 60, 0.25), (66, 8, 30, 18, 0.35), (66, 30, 30, 6, 0.25), (66, 39, 30, 6, 0.25), (66, 48, 30, 6, 0.25)],
        .text: [(8, 14, 24, 4, 0.6), (8, 22, 18, 3, 0.4), (8, 29, 21, 3, 0.4), (8, 36, 15, 3, 0.4), (8, 43, 19, 3, 0.4)],
    ]

    var body: some View {
        Button(action: action) {
            VStack(spacing: 7) {
                Canvas { g, size in
                    let k = size.width / 100
                    for (i, p) in (Self.panels[layout] ?? []).enumerated() {
                        g.fill(Path(roundedRect: CGRect(x: p.0 * k, y: p.1 * k, width: p.2 * k, height: p.3 * k), cornerRadius: 1.5),
                               with: .color(on && i == 0 ? Theme.accent.opacity(0.55) : .white.opacity(p.4)))
                    }
                }
                .aspectRatio(100 / 60, contentMode: .fit)
                .background(Color.black.opacity(0.45))
                .clipShape(RoundedRectangle(cornerRadius: 6))
                .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(on ? Theme.accent : Theme.line, lineWidth: on ? 2 : 1))
                Text(layout.name).font(.system(size: 12, weight: on ? .semibold : .regular)).foregroundStyle(on ? .white : Theme.muted)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help(layout.label)
        .accessibilityLabel(layout.label).accessibilityAddTraits(on ? .isSelected : [])
    }
}
