import AVFoundation
import Combine
import FreefallClient
import SwiftUI

/// Enumerating and sorting installed voices is independent of rate edits
/// and session updates. Keep the list only for the system picker's lifetime.
final class InstalledVoices: ObservableObject {
    typealias Choice = (id: String, name: String)
    @Published private(set) var choices: [Choice]
    private var observer: AnyCancellable?

    init(center: NotificationCenter = .default, list: @escaping () -> [Choice] = { SystemSpeech.voices }) {
        choices = list()
        observer = center.publisher(for: AVSpeechSynthesizer.availableVoicesDidChangeNotification)
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in self?.choices = list() }
    }
}

struct SystemVoicePicker: View {
    @Binding var selection: String
    @StateObject private var voices = InstalledVoices()

    var body: some View {
        Picker("Voice", selection: $selection) {
            Text("Default").tag("")
            ForEach(voices.choices, id: \.id) { voice in Text(voice.name).tag(voice.id) }
        }
    }
}
