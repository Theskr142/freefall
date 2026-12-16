import AVFoundation
import Testing
@testable import FreefallClient

// Create the audio fixtures one at a time without occupying the UI actor.
@Suite(.serialized)
struct SystemSpeechRateTests {
    @Test func systemRateChangesReuseTheSynthesizerForNewUtterancesOnly() throws {
        let session = ClientSession(config: SessionConfig())
        var settings = SpeechSettings(enabled: true, rate: 0)
        session.setSpeech(settings, key: { nil })
        let initial = try #require(session.speaker as? SystemSpeech)
        let before = try #require(initial.utterance("First"))

        settings.rate = 1.5
        session.setSpeech(settings, key: { Issue.record("Unexpected key lookup"); return nil })
        let after = try #require(session.speaker as? SystemSpeech)
        #expect(initial === after)
        #expect(before.rate == AVSpeechUtteranceMinimumSpeechRate)
        #expect(after.utterance("Next")?.rate == AVSpeechUtteranceMaximumSpeechRate)

        settings.voice = "test-unknown-voice"
        session.setSpeech(settings, key: { nil })
        #expect(session.speaker !== initial)
        settings.enabled = false
        session.setSpeech(settings, key: { nil })
        #expect(session.speaker == nil)
    }

    @Test func aLocalFallbackDoesNotSkipTheNextCloudKeyCheck() {
        let session = ClientSession(config: SessionConfig())
        var lookups = 0
        var settings = SpeechSettings(enabled: true, engine: .openai)
        for rate in [0.1, 0.7] {
            settings.rate = rate
            session.setSpeech(settings, key: { lookups += 1; return nil })
            #expect(session.speaker is SystemSpeech)
        }
        #expect(lookups == 2)
        session.setSpeech(nil, key: { nil })
        #expect(session.speaker == nil)
    }
}
