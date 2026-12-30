import AVFoundation
import SwiftUI

/// The player: the clip, a bar with its bookmarks under it, and one row of buttons. The Windows app's looks the same
/// (ClipView in Clips.cs). While trimming or changing a bookmark, the bar gets a handle on each end of the part.
struct ClipPlayer: View {
    @ObservedObject private var preview = ClipPreview.shared
    @ObservedObject private var lib = ClipLibrary.shared

    /// What the bar and the buttons take under the picture.
    static let controlsHeight = Theme.s(66)
    private static let mark = Theme.s(10), playhead = Theme.s(14), handle = Theme.s(8)

    var body: some View {
        VStack(spacing: 0) {
            VideoSurface(player: preview.player)
                .contentShape(Rectangle()).onTapGesture { preview.togglePlay() }
            VStack(spacing: Theme.s(4)) {
                Group {
                    if let trim = preview.trim { editor(trim.part, trim.shown) { preview.moveTrim(start: $0, to: $1) } }
                    else if let editing = preview.editing, let part = preview.marks?.parts[editing.mark] {
                        editor(Double(part.lowerBound) / 1000...Double(part.upperBound) / 1000, editing.shown) { preview.moveMark(start: $0, to: $1) }
                    } else { bar(preview.length ?? 0) }
                }
                .frame(height: Theme.s(24)).padding(.horizontal, Self.handle)
                ViewThatFits(in: .horizontal) { // narrow players leave the frame buttons out while there's something to save
                    buttons(steps: true)
                    buttons(steps: false)
                }
                .frame(height: Theme.s(30))
            }
            .padding(.horizontal, Theme.s(10)).frame(height: Self.controlsHeight)
        }
        .background(.black)
        .foregroundStyle(.white)
        .environment(\.colorScheme, .dark)
        .task(id: preview.item?.url) { if let item = preview.item { await lib.ensureLoaded(item) } }
    }

    // MARK: Bar

    private var track: some View { Capsule().fill(.white.opacity(0.15)).frame(height: Theme.s(4)) }

    /// Follows the player, 20 times a second.
    private func following<V: View>(@ViewBuilder _ content: @escaping (Double) -> V) -> some View {
        TimelineView(.periodic(from: .now, by: 0.05)) { _ in content(max(preview.player.currentTime().seconds, 0)) }
    }

    private func playhead(at x: CGFloat) -> some View {
        Rectangle().fill(.white).frame(width: Theme.s(2), height: Self.playhead).offset(x: x - Theme.s(1))
    }

    private func bar(_ length: Double) -> some View {
        GeometryReader { g in
            let perSecond = length > 0 ? g.size.width / length : 0, reach = perSecond > 0 ? Theme.s(6) / perSecond : 0
            ZStack(alignment: .leading) {
                track
                following { Capsule().fill(.white.opacity(0.7)).frame(width: min($0 * perSecond, g.size.width), height: Theme.s(4)) }
                ForEach(preview.marks?.parts ?? [], id: \.self) { p in
                    RoundedRectangle(cornerRadius: Theme.s(2)).fill(Theme.accent.opacity(0.75))
                        .frame(width: max(Double(p.upperBound - p.lowerBound) / 1000 * perSecond, Theme.s(3)), height: Self.mark)
                        .offset(x: Double(p.lowerBound) / 1000 * perSecond)
                }
                following { playhead(at: min($0 * perSecond, g.size.width)) }
            }
            .frame(maxHeight: .infinity)
            .contentShape(Rectangle())
            .gesture(DragGesture(minimumDistance: 0).onChanged { drag in
                guard perSecond > 0 else { return }
                let t = min(max(drag.location.x / perSecond, 0), length)
                preview.seek(preview.marks?.snap(t, within: reach) ?? t)
            })
            .simultaneousGesture(SpatialTapGesture(count: 2).onEnded { tap in
                guard perSecond > 0, let i = preview.marks?.at(tap.location.x / perSecond, within: reach) else { return }
                preview.editMark(i, length: length)
            })
        }
        .help(preview.marks == nil ? "" : "Highlighted: your bookmarks. Click the start of one to jump to it, double-click to change it.")
        .accessibilityElement()
        .accessibilityLabel("Position")
        .accessibilityValue(clockText(preview.player.currentTime().seconds))
        .accessibilityAdjustableAction { preview.seek(min(max(preview.player.currentTime().seconds + ($0 == .increment ? 5 : -5), 0), length)) }
    }

    /// The bar with a handle on each end of `part`, showing only the seconds in `shown`.
    private func editor(_ part: ClosedRange<Double>, _ shown: ClosedRange<Double>, move: @escaping (_ start: Bool, _ to: Double) -> Void) -> some View {
        GeometryReader { g in
            let perSecond = g.size.width / max(shown.upperBound - shown.lowerBound, 0.001)
            let x = { (t: Double) in (min(max(t, shown.lowerBound), shown.upperBound) - shown.lowerBound) * perSecond }
            ZStack(alignment: .leading) {
                track
                Rectangle().fill(Theme.accent.opacity(0.75)).frame(width: max(x(part.upperBound) - x(part.lowerBound), 1), height: Self.mark).offset(x: x(part.lowerBound))
                following { playhead(at: x($0)) }
                ForEach([true, false], id: \.self) { first in
                    let at = first ? part.lowerBound : part.upperBound
                    RoundedRectangle(cornerRadius: Theme.s(3)).fill(Theme.accent)
                        .frame(width: Self.handle, height: Theme.s(20))
                        .contentShape(Rectangle().inset(by: -Theme.s(3)))
                        .offset(x: first ? x(at) - Self.handle : x(at)) // outside the part, so they never cover each other
                        .gesture(DragGesture(minimumDistance: 0, coordinateSpace: .named("bar")).onChanged { move(first, shown.lowerBound + $0.location.x / perSecond) })
                        .accessibilityLabel(first ? "Start" : "End")
                        .accessibilityValue(clockText(at))
                        .accessibilityAdjustableAction { move(first, at + ($0 == .increment ? 1 : -1)) }
                }
            }
            .frame(maxHeight: .infinity)
            .contentShape(Rectangle())
            .gesture(DragGesture(minimumDistance: 0).onChanged { preview.seek(shown.lowerBound + min(max($0.location.x, 0), g.size.width) / perSecond) })
            .coordinateSpace(name: "bar")
        }
    }

    // MARK: Buttons

    private func buttons(steps: Bool) -> some View {
        HStack(spacing: Theme.s(6)) {
            following { _ in
                let playing = preview.player.timeControlStatus != .paused
                button(playing ? "pause.fill" : "play.fill", "Play or pause (Space)") { preview.togglePlay() }
            }
            if steps {
                button("backward.frame.fill", "Back a frame (←)") { preview.step(-1) }
                button("forward.frame.fill", "Forward a frame (→)") { preview.step(1) }
            }
            following { now in
                Text(clock(now)).font(Theme.mono(10.5)).foregroundStyle(Theme.muted).lineLimit(1).fixedSize().padding(.leading, Theme.s(4))
            }
            Spacer(minLength: Theme.s(6))
            if preview.trim != nil {
                Chip(title: preview.trimLabel, icon: "scissors") { preview.confirmTrim() }.help("Save the part between the handles (Return)")
                Chip(title: "Cancel", icon: "xmark") { preview.cancelTrim() }.help("Cancel (Esc)")
            } else if preview.editing != nil {
                Chip(title: "Trim", icon: "scissors") { preview.trimMark() }.help("Save this part as a clip of its own")
                Chip(title: "Remove", icon: "bookmark.slash") { preview.removeMark() }.help("Removes the bookmark, not the footage")
                Chip(title: "Done", icon: "checkmark") { preview.endMarkEdit() }.help("Keep the bookmark like this (Return)")
            } else {
                button(preview.muted || preview.volume == 0 ? "speaker.slash.fill" : "speaker.wave.2.fill", "Mute (M)") { preview.muted.toggle() }
                VolumeBar(value: $preview.volume).frame(width: Theme.s(70), height: Theme.s(24)).opacity(preview.muted ? 0.4 : 1)
            }
        }
    }

    private func button(_ icon: String, _ help: String, action: @escaping () -> Void) -> some View {
        CircleButton(icon: icon, size: 24, action: action).help(help).accessibilityLabel(help)
    }

    private func clock(_ now: Double) -> String {
        if let trim = preview.trim { return "\(clockText(trim.part.upperBound - trim.part.lowerBound)) kept" }
        if let editing = preview.editing, let part = preview.marks?.parts[editing.mark] { return clockText(Double(part.upperBound - part.lowerBound) / 1000) }
        return "\(clockText(now)) / \(clockText(preview.length ?? 0))"
    }
}

/// "0:05", "1:02:03": a place in a clip.
func clockText(_ seconds: Double) -> String {
    let t = seconds.isFinite ? max(Int(seconds), 0) : 0
    return t < 3600 ? String(format: "%d:%02d", t / 60, t % 60) : String(format: "%d:%02d:%02d", t / 3600, t / 60 % 60, t % 60)
}

/// The volume, 0 to 100: a thin track filled up to a round knob.
private struct VolumeBar: View {
    @Binding var value: Int

    var body: some View {
        GeometryReader { g in
            let knob = Theme.s(5), room = max(g.size.width - knob * 2, 1), x = room * Double(value) / 100
            ZStack(alignment: .leading) {
                Capsule().fill(.white.opacity(0.15)).frame(width: room, height: Theme.s(4)).offset(x: knob)
                Capsule().fill(.white.opacity(0.7)).frame(width: x, height: Theme.s(4)).offset(x: knob)
                Circle().fill(.white).frame(width: knob * 2, height: knob * 2).offset(x: x)
            }
            .frame(maxHeight: .infinity)
            .contentShape(Rectangle())
            .gesture(DragGesture(minimumDistance: 0).onChanged { value = min(max(Int((($0.location.x - knob) / room * 100).rounded()), 0), 100) })
        }
        .help("Volume")
        .accessibilityElement()
        .accessibilityLabel("Volume")
        .accessibilityValue("\(value)%")
        .accessibilityAdjustableAction { value = min(max(value + ($0 == .increment ? 5 : -5), 0), 100) }
    }
}

/// Just the picture, without the system's own controls.
private struct VideoSurface: NSViewRepresentable {
    let player: AVPlayer

    final class Surface: NSView {
        let video = AVPlayerLayer()
        override func layout() {
            super.layout()
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            video.frame = bounds
            CATransaction.commit()
        }
    }

    func makeNSView(context: Context) -> Surface {
        let v = Surface()
        v.wantsLayer = true
        v.video.player = player
        v.video.videoGravity = .resizeAspect
        v.layer!.addSublayer(v.video)
        return v
    }

    func updateNSView(_ v: Surface, context: Context) {}
    static func dismantleNSView(_ v: Surface, coordinator: ()) { v.video.player = nil }
}
