import AVFoundation
import Testing
@testable import FreefallApp

struct VoiceRateEditTests {
    @MainActor @Test func systemVoicesAreReadOnceAndRefreshWhenTheListChanges() async {
        let center = NotificationCenter()
        var calls = 0
        let voices = InstalledVoices(center: center) {
            calls += 1
            return [(id: String(calls), name: "Example")]
        }
        for _ in 0..<10 {
            #expect(voices.choices.first?.id == "1")
        }
        #expect(calls == 1)
        center.post(name: AVSpeechSynthesizer.availableVoicesDidChangeNotification, object: nil)
        await withCheckedContinuation { continuation in
            DispatchQueue.main.async { continuation.resume() }
        }
        #expect(voices.choices.first?.id == "2")
        #expect(calls == 2)
    }

    @Test func draggingPreviewsEveryValueButCommitsOnlyTheLast() {
        var edit = VoiceRateEdit()
        var rates: [Double] = []
        edit.begin(0.5)
        for i in 1...60 {
            let rate = Double(i) / 60
            edit.change(rate) { rates.append($0) }
            #expect(edit.preview == rate)
        }
        #expect(rates.isEmpty)
        edit.finish(0.5) { rates.append($0) }
        #expect(edit.preview == nil)
        #expect(rates == [1])
        // Losing the pane and receiving the final edit callback can both finish a drag.
        edit.finish(0.5) { rates.append($0) }
        #expect(rates == [1])
    }

    @Test func noDragCommitsImmediatelyAndReturningToTheOriginalRateDoesNothing() {
        var edit = VoiceRateEdit()
        var rates: [Double] = []
        edit.change(0.3) { rates.append($0) }
        #expect(rates == [0.3])
        edit.begin(0.3)
        edit.change(0.9) { rates.append($0) }
        edit.change(0.3) { rates.append($0) }
        edit.finish(0.3) { rates.append($0) }
        #expect(rates == [0.3])
        edit.change(0.4) { rates.append($0) }
        #expect(rates == [0.3, 0.4])
    }
}
