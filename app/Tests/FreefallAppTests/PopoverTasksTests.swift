import Foundation
import Testing
@testable import FreefallApp

struct PopoverTasksTests {
    @Test func retainsTheFirstActiveAndThreeNonActiveTasksInOrder() {
        let cases = [
            [], ["active"], ["done", "queued"], ["active", "active", "done", "stopped", "queued", "done"],
            ["queued", "done", "stopped", "done", "active"], ["done", "done", "done", "done"],
        ]
        for states in cases {
            let records = states.enumerated().map { i, state in
                TaskRecord(id: String(i), title: "Test", state: state, started: Date(timeIntervalSince1970: 0), mode: "dry-run")
            }
            let visible = PopoverTasks(records)
            #expect(visible.current == records.first { $0.state == "active" })
            #expect(visible.recent == Array(records.filter { $0.state != "active" }.prefix(3)))
        }
    }

    @MainActor @Test func recentTimesKeepTheirThresholdsAndLocalWeekdays() {
        let now = Date(timeIntervalSince1970: 1_700_000_000)
        for (seconds, label) in [(0, "1 m"), (3599, "59 m"), (3600, "1 h"), (86399, "23 h")] {
            #expect(PopoverView.ago(now.addingTimeInterval(-Double(seconds)), now: now) == label)
        }
        let old = DateFormatter()
        old.dateFormat = "EEE"
        for days in 1...7 {
            let date = now.addingTimeInterval(-86400 * Double(days))
            #expect(PopoverView.ago(date, now: now) == old.string(from: date))
        }
    }
}
