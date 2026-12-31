import SwiftUI

/// Clips being blurred or converted, one at a time in the order they were asked for: blur alone takes all the computer has.
@MainActor
final class ClipQueue: ObservableObject {
    static let shared = ClipQueue()

    struct Job: Identifiable {
        let id = UUID(), source: URL, doing: String
        /// Add-ons run to their end once they've started.
        let canStop: Bool
        var progress = 0.0
        fileprivate let work: Work
    }
    /// Starts out cancelled when it was stopped while it waited.
    typealias Work = @MainActor (_ progress: @escaping @MainActor (Double) -> Void) async -> Void

    /// The first one is running, the others wait.
    @Published private(set) var jobs: [Job] = []
    private var running: Task<Void, Never>?

    @discardableResult
    func add(_ source: URL, doing: String, canStop: Bool, _ work: @escaping Work) -> UUID {
        let job = Job(source: source, doing: doing, canStop: canStop, work: work)
        jobs.append(job)
        if running == nil { next() }
        return job.id
    }

    private func next() {
        guard let job = jobs.first else { running = nil; return }
        running = Task {
            await job.work { p in if self.jobs.first?.id == job.id { self.jobs[0].progress = p } }
            jobs.removeFirst()
            next()
        }
    }

    func canStop(_ id: UUID) -> Bool { jobs.first { $0.id == id }.map { $0.canStop || isWaiting(id) } ?? false }
    func isWaiting(_ id: UUID) -> Bool { jobs.dropFirst().contains { $0.id == id } }

    func stop(_ id: UUID) {
        guard canStop(id), let i = jobs.firstIndex(where: { $0.id == id }) else { return }
        if i == 0 { running?.cancel(); return }
        let job = jobs.remove(at: i)
        Task { await job.work { _ in } }.cancel()
    }

    func stopAll() { for job in jobs.reversed() { stop(job.id) } }

    /// Whether a clip has to stay where it is for now.
    func uses(_ clip: URL) -> Bool { jobs.contains { $0.source.standardizedFileURL == clip.standardizedFileURL } }

    /// "Blurring Replay …, 42%", for the menu bar.
    var lines: [String] {
        jobs.enumerated().map { i, job in
            let name = job.source.deletingPathExtension().lastPathComponent
            return i == 0 ? "\(job.doing): \(name), \(Int(job.progress * 100))%" : "Waiting: \(name)"
        }
    }
    /// "42%", and how many wait behind it: "42% +2". Empty when there's nothing to do.
    var short: String { jobs.first.map { "\(Int($0.progress * 100))%" + (jobs.count > 1 ? " +\(jobs.count - 1)" : "") } ?? "" }
}

/// Under the player: what's being blurred or converted and what waits, each with a way to stop it. Nothing while there's none.
struct QueueRows: View {
    @ObservedObject private var queue = ClipQueue.shared

    var body: some View {
        if !queue.jobs.isEmpty {
            VStack(alignment: .leading, spacing: Theme.s(5)) {
                if let first = queue.jobs.first { row(first, waits: false) }
                // shortcut: a longer queue is only counted, until the overlay has a page for it.
                ForEach(queue.jobs.dropFirst().prefix(3)) { row($0, waits: true) }
                if queue.jobs.count > 4 { Text("and \(queue.jobs.count - 4) more").foregroundStyle(.secondary) }
            }
            .font(Theme.font(10.5))
        }
    }

    private func row(_ job: ClipQueue.Job, waits: Bool) -> some View {
        HStack(spacing: Theme.s(8)) {
            Text(job.source.deletingPathExtension().lastPathComponent).lineLimit(1).truncationMode(.middle)
            Spacer(minLength: 0)
            if !waits { ProgressView(value: job.progress).tint(Theme.accent).frame(width: Theme.s(120)) }
            Text(waits ? "Waiting" : "\(job.doing)… \(Int(job.progress * 100))%").foregroundStyle(.secondary).monospacedDigit().fixedSize()
            if waits || job.canStop {
                Chip(title: waits ? "Remove" : "Stop", icon: "xmark") { ClipQueue.shared.stop(job.id) }
                    .help("Nothing is saved. The original clip stays as it is.")
            }
        }
    }
}
