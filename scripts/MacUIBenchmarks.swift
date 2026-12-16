// Fork-only. Invoke on a Mac using scripts/measure-mac-ui.sh.
// Timings are for the production Swift data paths. No window, input, model or audio is started.
import AVFoundation
import Combine
import FreefallCore
import Foundation
import FreefallClient
import Testing
@testable import FreefallApp

private func median(_ values: [Double]) -> Double { values.sorted()[values.count / 2] }
private func micros(_ start: UInt64) -> Double {
    Double(DispatchTime.now().uptimeNanoseconds - start) / 1_000
}
private func report(_ title: String, _ a: [Double], _ b: [Double], _ extra: String = "") {
    let old = median(a), new = median(b)
    print("MAC_UI \(title) " + String(format: "%.3f -> %.3f us (%.2fx)", old, new, old / max(new, 0.000001)) + extra)
}

@MainActor
struct MacUIBenchmarks {
    private func records(_ n: Int) -> [TaskRecord] {
        let now = Date().timeIntervalSinceReferenceDate.rounded(.down)
        return (0..<n).map { index in
            let start = Date(timeIntervalSinceReferenceDate: now - Double(index * 5 * 3600 + 60))
            var t = TaskRecord(id: UUID().uuidString, run: "s_0123456789abcdef0123456789abcdef/\(index)",
                               title: index % 3 == 0 ? "Draft a message in Mail \(index)" : "Search the directory for item \(index)",
                               state: "done", started: start, ended: start.addingTimeInterval(8), mode: "dry-run")
            t.notes = ["Finished the synthetic task in dry run."]
            for i in 1...4 {
                t.steps.append(Step(id: String(format: "c_%012d", index * 4 + i), line: "scroll 512 350 0 -500",
                                    text: "Scrolled down", status: .done, via: "dry-run", see: 42, send: 4,
                                    think: 535, act: 50, app: 120, check: 80))
            }
            return t
        }
    }

    private func pair(_ title: String, _ loops: Int, samples: Int = 11, old: () -> Int, new: () -> Int) {
        var a: [Double] = [], b: [Double] = []
        func time(_ run: () -> Int) -> (Double, Int) {
            autoreleasepool {
                let start = DispatchTime.now().uptimeNanoseconds
                var total = 0
                for _ in 0..<loops { total &+= run() }
                return (micros(start) / Double(loops), total)
            }
        }
        let reference = old(), candidate = new()
        #expect(reference == candidate)
        for i in 0..<samples {
            let first = i.isMultiple(of: 2) ? time(old) : time(new)
            let last = i.isMultiple(of: 2) ? time(new) : time(old)
            #expect(first.1 == last.1)
            a.append(i.isMultiple(of: 2) ? first.0 : last.0)
            b.append(i.isMultiple(of: 2) ? last.0 : first.0)
        }
        report(title, a, b)
    }

    @inline(never) private func oldRecent(_ tasks: [TaskRecord]) -> [TaskRecord] {
        Array(tasks.filter { $0.state != "active" }.prefix(3))
    }

    @inline(never) private func oldAgo(_ date: Date, now: Date) -> String {
        let s = now.timeIntervalSince(date)
        if s < 3600 { return "\(max(1, Int(s / 60))) m" }
        if s < 86400 { return "\(Int(s / 3600)) h" }
        let f = DateFormatter()
        f.dateFormat = "EEE"
        return f.string(from: date)
    }

    @inline(never) private func popover(_ tasks: [TaskRecord], changed: Bool, dates: Bool, now: Date) -> Int {
        let recent: [TaskRecord], current: TaskRecord?, empty: Bool
        if changed {
            let s = PopoverTasks(tasks)
            current = s.current
            empty = s.recent.isEmpty
            recent = s.recent
        } else {
            current = tasks.first { $0.state == "active" }
            empty = oldRecent(tasks).isEmpty
            recent = oldRecent(tasks)
        }
        var result = (current?.id.utf8.count ?? 0) + (empty ? 0 : recent.count)
        if dates {
            for t in recent {
                let label = changed ? PopoverView.ago(t.started, now: now) : oldAgo(t.started, now: now)
                result += label.utf8.count
            }
        }
        return result
    }

    @inline(never) private func warmPopover(_ state: AppState, dates: Bool, now: Date) -> Int {
        let current = state.current, empty = state.recent.isEmpty, recent = state.recent
        var result = (current?.id.utf8.count ?? 0) + (empty ? 0 : recent.count)
        if dates {
            for t in recent { result += PopoverView.ago(t.started, now: now).utf8.count }
        }
        return result
    }

    private typealias Results = (rows: [TaskRecord], groups: [(String, [HistoryView.Row])])

    @inline(never) private func history(_ tasks: [TaskRecord], _ term: String, _ changed: Bool,
                                       clicked: String? = nil, prepared: Results? = nil) -> Int {
        let visible = prepared?.rows ?? HistoryView.filter(tasks, matching: term)
        if changed {
            let groups = prepared?.groups ?? HistoryView.groups(visible)
            let selected = HistoryView.detailTask(from: visible, selection: clicked ?? tasks.last?.id)
            return groups.reduce(selected?.title.utf8.count ?? 0) { $0 &* 31 &+ $1.1.count }
        } else {
            let cal = Calendar.current
            var today: [TaskRecord] = [], yesterday: [TaskRecord] = [], earlier: [TaskRecord] = []
            for t in visible {
                if cal.isDateInToday(t.started) { today.append(t) }
                else if cal.isDateInYesterday(t.started) { yesterday.append(t) }
                else { earlier.append(t) }
            }
            let groups = [("Today", today), ("Yesterday", yesterday), ("Earlier", earlier)].filter { !$0.1.isEmpty }
            let detail = HistoryView.filter(tasks, matching: term)
            let selection = clicked ?? tasks.last?.id
            let selected = detail.first { $0.id == selection } ?? detail.first { $0.state != "active" } ?? detail.first
            return groups.reduce(selected?.title.utf8.count ?? 0) { $0 &* 31 &+ $1.1.count }
        }
    }

    // A conservative comparison of just the detail pane. Neither side groups the list.
    @inline(never) private func detailOnly(_ tasks: [TaskRecord], _ term: String, _ selection: String?, _ visible: [TaskRecord]?) -> Int {
        if let visible {
            return HistoryView.detailTask(from: visible, selection: selection)?.title.utf8.count ?? 0
        }
        let filtered = HistoryView.filter(tasks, matching: term)
        let selected = filtered.first { $0.id == selection } ?? filtered.first { $0.state != "active" } ?? filtered.first
        return selected?.title.utf8.count ?? 0
    }

    private func lists() throws {
        let suite = "ai.freefall.mac-bench.\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let state = AppState(store: defaults)
        for n in [25, 200] {
            var rows = records(n)
            let now = Date()
            for active in [false, true] {
                rows[0].state = active ? "active" : "done"
                state.tasks = rows
                let kind = active ? "active" : "idle"
                pair("popover \(n) \(kind) warm", 250,
                     old: { popover(rows, changed: false, dates: false, now: now) },
                     new: { warmPopover(state, dates: false, now: now) })
                pair("popover \(n) \(kind) cold", 250,
                     old: { popover(rows, changed: false, dates: false, now: now) },
                     new: { popover(rows, changed: true, dates: false, now: now) })
            }
            rows[0].state = "done"
            state.tasks = rows
            for days in [0, 3] {
                let time = now.addingTimeInterval(Double(days * 86400))
                for t in rows.prefix(3) {
                    let reference = oldAgo(t.started, now: time)
                    #expect(PopoverView.ago(t.started, now: time) == reference)
                }
                pair("warm labels \(n) day+\(days)", 40,
                     old: { popover(rows, changed: false, dates: true, now: time) },
                     new: { warmPopover(state, dates: true, now: time) })
            }
            pair("history \(n) empty", 12, old: { history(rows, "", false) }, new: { history(rows, "", true) })
            let visible = HistoryView.filter(rows, matching: "draft")
            let results: Results = (visible, HistoryView.groups(visible))
            let ids = [visible[1].id, visible.last!.id, visible[visible.count / 2].id, visible.first!.id]
            pair("history \(n) four matched selections", 3,
                 old: { ids.reduce(0) { $0 &+ history(rows, "draft", false, clicked: $1) } },
                 new: { ids.reduce(0) { $0 &+ history(rows, "draft", true, clicked: $1, prepared: results) } })
            pair("history \(n) detail only", 6,
                 old: { ids.reduce(0) { $0 &+ detailOnly(rows, "draft", $1, nil) } },
                 new: { ids.reduce(0) { $0 &+ detailOnly(rows, "draft", $1, visible) } })
            let prefixes = ["d", "dr", "dra", "draf", "draft"]
            pair("history \(n) five prefixes", 3,
                 old: { prefixes.reduce(0) { $0 &+ history(rows, $1, false) } },
                 new: { prefixes.reduce(0) { $0 &+ history(rows, $1, true) } })
        }
    }

    private func persistence() throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let url = dir.appendingPathComponent("synthetic.json")
        let session = "s_0123456789abcdef0123456789abcdef"
        let original = records(200)
        var running = original
        running[0].state = "active"
        running[0].ended = nil
        running[0].steps = []
        var sequence = [running]
        for step in original[0].steps {
            running[0].steps.append(step)
            sequence.append(running)
        }
        sequence.append(original)
        // 25 old records sent again at both ends of a one-step task.
        var finished = sequence[1]
        finished[0].state = "done"
        finished[0].ended = original[0].ended
        let replay = Array(repeating: original, count: 25) + [sequence[0]] + Array(repeating: sequence[1], count: 26) + [finished]
        for inputs in [[original], sequence, replay] {
            var a: [Double] = [], submit: [Double] = [], drain: [Double] = [], counts: [Double] = []
            var writes = 0
            let writer = HistoryWriter { data in
                try data.write(to: url, options: .atomic)
                writes += 1
            }
            func trial(_ changed: Bool, sample: Bool) throws {
                if FileManager.default.fileExists(atPath: url.path) { try FileManager.default.removeItem(at: url) }
                writes = 0
                let start = DispatchTime.now().uptimeNanoseconds
                for tasks in inputs {
                    if changed {
                        writer.save(tasks, session: session)
                    } else {
                        let data = try JSONEncoder().encode(TaskBook.retainingHistory(tasks, session: session))
                        try data.write(to: url, options: .atomic)
                    }
                }
                let visible = micros(start)
                if changed { writer.flush() }
                let total = micros(start)
                let decoded = try JSONDecoder().decode([TaskRecord].self, from: Data(contentsOf: url))
                #expect(decoded == inputs.last!)
                if sample {
                    if changed {
                        submit.append(visible)
                        drain.append(total)
                        counts.append(Double(writes))
                    } else {
                        a.append(total)
                    }
                }
            }
            for i in 0...9 {
                try trial(i.isMultiple(of: 2), sample: i > 0)
                try trial(!i.isMultiple(of: 2), sample: i > 0)
            }
            report("writer \(inputs.count) handoff", a, submit)
            report("writer \(inputs.count) incl flush", a, drain, " median writes \(median(counts))")
        }
    }

    private final class Book: ObservableObject {
        @Published var tasks: [TaskRecord] = []
    }

    // Include the cost of changing a live @Published task array while a save
    // can still hold an older version. Each event reaches the real TaskBook.
    private func eventBursts() throws {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: url) }
        let session = "s_0123456789abcdef0123456789abcdef"
        var source = records(200)
        let finished = source[0].ended!
        let finalStep = source[0].steps[0]
        let blank = Step(id: finalStep.id, line: finalStep.line, text: finalStep.text, status: .done, via: finalStep.via)
        source[0].steps = []
        source[0].ended = nil
        source[0].state = "queued"
        var expected = source
        expected[0].state = "done"
        expected[0].ended = finished
        expected[0].steps = [finalStep]
        let active = TaskUpdated(taskID: "0", state: "active", title: source[0].title)
        let done = TaskUpdated(taskID: "0", state: "done", title: source[0].title)
        let book = Book()
        var publications = 0
        let observations = book.$tasks.sink { _ in publications += 1 }
        defer { observations.cancel() }
        for count in [0, 25] {
            let previous = (0..<count).map { TaskUpdated(taskID: String($0 + 1), state: "done", title: source[$0 + 1].title) }
            var a: [Double] = [], b: [Double] = [], all: [Double] = [], totals: [Double] = []
            var writes = 0
            let writer = HistoryWriter { data in
                try data.write(to: url, options: .atomic)
                writes += 1
            }
            func trial(_ changed: Bool, sample: Bool) throws {
                book.tasks = source
                writes = 0
                try JSONEncoder().encode(source).write(to: url, options: .atomic)
                func save() throws {
                    if changed {
                        writer.save(book.tasks, session: session)
                    } else {
                        try JSONEncoder().encode(TaskBook.retainingHistory(book.tasks, session: session)).write(to: url, options: .atomic)
                    }
                }
                func apply(_ event: TaskUpdated) throws {
                    TaskBook.update(event, session: session, mode: "dry-run", in: &book.tasks, now: finished)
                    try save()
                }
                let start = DispatchTime.now().uptimeNanoseconds
                for t in previous { try apply(t) }
                try apply(active)
                TaskBook.record(blank, session: session, in: &book.tasks)
                let (i, j) = TaskBook.stepIndex(cmd: blank.id, session: session, in: book.tasks)!
                publications = 0
                if changed {
                    var step = book.tasks[i].steps[j]
                    step.see = finalStep.see
                    step.send = finalStep.send
                    step.think = finalStep.think
                    step.act = finalStep.act
                    step.app = finalStep.app
                    step.check = finalStep.check
                    book.tasks[i].steps[j] = step
                } else {
                    book.tasks[i].steps[j].see = finalStep.see
                    book.tasks[i].steps[j].send = finalStep.send
                    book.tasks[i].steps[j].think = finalStep.think
                    book.tasks[i].steps[j].act = finalStep.act
                    book.tasks[i].steps[j].app = finalStep.app
                    book.tasks[i].steps[j].check = finalStep.check
                }
                let clockPublications = publications
                try save()
                for t in previous { try apply(t) }
                try apply(done)
                let caller = micros(start)
                if changed { writer.flush() }
                let total = micros(start)
                #expect(clockPublications == (changed ? 1 : 6))
                let decoded = try JSONDecoder().decode([TaskRecord].self, from: Data(contentsOf: url))
                #expect(decoded == expected)
                if sample {
                    if changed { b.append(caller); all.append(total); totals.append(Double(writes)) }
                    else { a.append(total) }
                }
            }
            for i in 0...9 {
                try trial(i.isMultiple(of: 2), sample: i > 0)
                try trial(!i.isMultiple(of: 2), sample: i > 0)
            }
            report("writer events \(count * 2 + 3) caller", a, b)
            report("writer events \(count * 2 + 3) incl flush", a, all, " median writes \(median(totals))")
        }
    }

    @inline(never) private func readRate(_ value: Double) -> Int { Int((value * 1000).rounded()) }

    // Include the published rate and isolated UserDefaults. Read back each
    // preview so this measures all updates, even in a release build.
    private func savedRate() throws {
        let suite = "ai.freefall.rate-bench.\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let otherSuite = suite + ".other"
        let otherDefaults = try #require(UserDefaults(suiteName: otherSuite))
        defer { otherDefaults.removePersistentDomain(forName: otherSuite) }
        let before = AppState(store: defaults), after = AppState(store: otherDefaults)
        for state in [before, after] {
            state.voiceEngine = .system
            state.voiceName = ""
            state.voiceOn = true
            state.voiceRate = 0
        }
        let initial = ClientSession(config: SessionConfig())
        let candidate = ClientSession(config: SessionConfig())
        initial.setSpeech(before.speechSettings, key: { nil })
        candidate.setSpeech(after.speechSettings, key: { nil })
        let values = (1...60).map { Double($0) / 60 }
        after.session = candidate
        func drag(_ changed: Bool) -> Int {
            // Attach the candidate for the real settings didSet. For upstream
            // run the original session swap after the same defaults write.
            let state = changed ? after : before
            let store = changed ? otherDefaults : defaults
            let start = state.voiceRate
            let forward = start == 0
            var edit = VoiceRateEdit()
            var checksum = 0
            if changed { edit.begin(start) }
            for position in values {
                let value = forward ? position : 1 - position
                if changed {
                    edit.change(value) { state.voiceRate = $0 }
                    checksum += readRate(edit.preview ?? state.voiceRate)
                } else {
                    state.voiceRate = value
                    initial.speakLive = state.liveVoice
                    initial.speaker?.stop()
                    initial.speaker = Speech.make(state.speechSettings, openAIKey: { nil })
                    checksum += readRate(state.voiceRate)
                }
            }
            if changed { edit.finish(start) { state.voiceRate = $0 } }
            precondition(state.voiceRate == (forward ? 1 : 0) && store.double(forKey: "voiceRate") == state.voiceRate)
            return checksum
        }
        pair("voice 60 edits (saved setting)", 1, samples: 9, old: { drag(false) }, new: { drag(true) })
        after.session = nil
    }

    private func voice() {
        let original = ClientSession(config: SessionConfig())
        let candidate = ClientSession(config: SessionConfig())
        var oldSettings = SpeechSettings(enabled: true, engine: .system, rate: 0)
        var settings = oldSettings
        original.setSpeech(oldSettings, key: { nil })
        candidate.setSpeech(settings, key: { nil })
        func change(_ rate: Double) {
            settings.rate = rate
            candidate.setSpeech(settings, key: { nil })
        }
        func upstream(_ rate: Double) {
            // The upstream setSpeech path for an enabled system voice.
            oldSettings.rate = rate
            original.speaker?.stop()
            original.speaker = Speech.make(oldSettings, openAIKey: { nil })
            precondition(original.speaker is SystemSpeech)
        }
        // Do not open audio, request permissions or speak.
        for count in [1, 60] {
            let values = (1...count).map { Double($0) / Double(count) }
            func drag(_ changed: Bool) -> Int {
                let forwards = (changed ? settings.rate : oldSettings.rate) == 0
                var edit = VoiceRateEdit()
                if changed && count > 1 { edit.begin(settings.rate) }
                for value in values {
                    let next = forwards ? value : 1 - value
                    if changed { edit.change(next, commit: change) } else { upstream(next) }
                }
                if changed && count > 1 { edit.finish(settings.rate, commit: change) }
                let end = changed ? settings : oldSettings
                precondition(end.rate == (forwards ? 1 : 0))
                return values.count
            }
            pair("voice \(count) edits (system engine)", 1, samples: 9, old: { drag(false) }, new: { drag(true) })
            let before = (original.speaker as? SystemSpeech)?.utterance("Example")?.rate
            let after = (candidate.speaker as? SystemSpeech)?.utterance("Example")?.rate
            #expect(before != nil && before == after)
        }
        func originalVoices() -> [(id: String, name: String)] {
            AVSpeechSynthesisVoice.speechVoices()
                .sorted { ($0.language, $0.name) < ($1.language, $1.name) }
                .map { ($0.identifier, "\($0.name) (\($0.language))") }
        }
        let installed = InstalledVoices()
        let reference = originalVoices()
        #expect(reference.map(\.id) == installed.choices.map(\.id))
        #expect(reference.map(\.name) == installed.choices.map(\.name))
        let count = installed.choices.count
        pair("system voices \(count) warm list", 10,
             old: { originalVoices().count }, new: { installed.choices.count })
        pair("system voices \(count) initial list", 1,
             old: { originalVoices().count }, new: { InstalledVoices().choices.count })
    }

    @Test func compare() throws {
        try lists()
        try persistence()
        try eventBursts()
        try savedRate()
        voice()
    }
}
