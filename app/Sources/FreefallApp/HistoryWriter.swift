import Foundation

/// The file is a complete snapshot. While a write is in flight, only the
/// newest pending snapshot needs to be encoded. Never wait for disk on a
/// task update, and never let an older write overtake a newer one.
final class HistoryWriter {
    private let queue = DispatchQueue(label: "ai.freefall.history", qos: .utility)
    private let lock = NSLock()
    private var pending: [TaskRecord]?
    private let write: (Data) throws -> Void

    init(write: @escaping (Data) throws -> Void) {
        self.write = write
    }

    func save(_ tasks: [TaskRecord]) {
        let snapshot = Array(tasks.prefix(200))
        lock.withLock {
            if pending == nil { queue.async { self.writePending() } }
            pending = snapshot
        }
    }

    private func writePending() {
        let snapshot = lock.withLock {
            defer { pending = nil }
            return pending
        }
        guard let snapshot else { return }
        try? write(JSONEncoder().encode(snapshot))
    }

    /// Called before a reload or a normal quit. The worker never needs the main queue.
    func flush() { queue.sync {} }
}
