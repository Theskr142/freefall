import Foundation
import Testing
@testable import FreefallApp

@MainActor
struct HistoryGroupingTests {
    private func task(_ id: String, _ date: Date, _ state: String = "done") -> TaskRecord {
        TaskRecord(id: id, title: "Test \(id)", state: state, started: date, mode: "dry-run")
    }

    @Test func localDaysAreHalfOpenAndCanChangeLength() throws {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = try #require(TimeZone(identifier: "America/New_York"))
        for (month, day, hours) in [(3, 11, 23), (11, 4, 25)] {
            let start = try #require(calendar.date(from: DateComponents(year: 2024, month: month, day: day)))
            let yesterday = start.addingTimeInterval(-3600 * Double(hours))
            let tomorrow = start.addingTimeInterval(86400)
            let tasks = [
                task("before", yesterday.addingTimeInterval(-1)), task("today", start),
                task("last", start.addingTimeInterval(-1)), task("first", yesterday),
                task("future", tomorrow), task("late", tomorrow.addingTimeInterval(-1)),
            ]
            let groups = HistoryView.groups(tasks, now: start, calendar: calendar)
            #expect(groups.map(\.0) == ["Today", "Yesterday", "Earlier"])
            #expect(groups.map { $0.1.map(\.id) } == [["today", "late"], ["last", "first"], ["before", "future"]])
            for row in groups.flatMap({ $0.1 }) {
                #expect(tasks[row.index].id == row.id)
            }
        }
    }

    @Test func sectionIndicesReferToTheSearchResults() {
        let date = Date(timeIntervalSince1970: 1_700_000_000)
        let tasks = [task("hidden", date), task("find-1", date), task("find-2", date.addingTimeInterval(-86400 * 3))]
        let visible = HistoryView.filter(tasks, matching: "find")
        let rows = HistoryView.groups(visible, now: date).flatMap { $0.1 }
        #expect(rows.map(\.id) == ["find-1", "find-2"])
        #expect(rows.map { visible[$0.index] } == Array(tasks.dropFirst()))
        #expect(HistoryView.detailTask(from: visible, selection: "hidden") == visible.first)
    }

    @Test func searchAndDetailKeepOriginalOrderEvenAcrossSections() {
        let now = Date(timeIntervalSince1970: 1_700_000_000)
        let active = task("first", now, "active")
        let queued = task("second", now.addingTimeInterval(-3 * 86400), "queued")
        let done = task("third", now)
        let visible = HistoryView.filter([active, queued, done], matching: "TEST")
        #expect(HistoryView.groups(visible, now: now).map(\.0) == ["Today", "Earlier"])
        #expect(HistoryView.groups([], now: now).isEmpty)
        #expect(HistoryView.detailTask(from: visible, selection: nil) == queued)
        #expect(HistoryView.detailTask(from: visible, selection: active.id) == active)
        #expect(HistoryView.detailTask(from: [active], selection: nil) == active)
    }
}
