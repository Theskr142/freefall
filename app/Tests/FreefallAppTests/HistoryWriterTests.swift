import Foundation
import Testing
@testable import FreefallApp

struct HistoryWriterTests {
    private func task(_ n: Int) -> TaskRecord {
        TaskRecord(id: String(n), run: "test/\(n)", title: "Task \(n)", state: "done",
                   started: Date(timeIntervalSince1970: 100), mode: "dry-run")
    }

    @Test func aSlowWriteKeepsOnlyTheLatestPendingSnapshot() throws {
        let started = DispatchSemaphore(value: 0)
        let release = DispatchSemaphore(value: 0)
        var saved: [[TaskRecord]] = []
        let writer = HistoryWriter { data in
            if saved.isEmpty {
                started.signal()
                #expect(release.wait(timeout: .now() + 5) == .success)
            }
            saved.append(try JSONDecoder().decode([TaskRecord].self, from: data))
        }
        writer.save([task(0)])
        try #require(started.wait(timeout: .now() + 5) == .success)
        var latest = task(1)
        latest.steps = [Step(id: "same", line: "scroll", text: "Scrolled", status: .done)]
        for i in 1...30 {
            latest.steps[0].check = Double(i)
            writer.save([latest])
        }
        let expected = latest
        latest.steps[0].check = nil
        release.signal()
        writer.flush()
        #expect(saved == [[task(0)], [expected]])
    }

    @Test func keepsTheExistingOnDiskLimitAndOrder() throws {
        var data = Data()
        let writer = HistoryWriter { data = $0 }
        let tasks = (1...250).map(task)
        writer.save(tasks)
        writer.flush()
        let decoded = try JSONDecoder().decode([TaskRecord].self, from: data)
        #expect(decoded == Array(tasks.prefix(200)))
    }

    @Test func aFailedWriteDoesNotBlockTheNextSaveOrAnEmptyHistory() throws {
        var attempts = 0
        var saved: [[TaskRecord]] = []
        let writer = HistoryWriter { data in
            attempts += 1
            if attempts == 1 { throw CocoaError(.fileWriteNoPermission) }
            saved.append(try JSONDecoder().decode([TaskRecord].self, from: data))
        }
        writer.save([task(1)])
        writer.flush()
        writer.save([task(2)])
        writer.flush()
        writer.save([])
        writer.flush()
        #expect(attempts == 3)
        #expect(saved == [[task(2)], []])
    }
}
