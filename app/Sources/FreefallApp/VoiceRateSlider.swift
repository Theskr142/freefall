import SwiftUI

/// Changing the saved rate rebuilds the session's speech engine. Keep a
/// drag local to the slider, and pass through edits without a drag (keys
/// and accessibility controls) immediately.
struct VoiceRateEdit {
    private(set) var preview: Double?

    mutating func begin(_ rate: Double) {
        preview = rate
    }

    mutating func change(_ rate: Double, commit: (Double) -> Void) {
        if preview == nil { commit(rate) } else { preview = rate }
    }

    mutating func finish(_ current: Double, commit: (Double) -> Void) {
        guard let value = preview else { return }
        preview = nil
        if value != current { commit(value) }
    }
}

struct VoiceRateSlider: View {
    @Binding var rate: Double
    @ViewState private var edit = VoiceRateEdit()

    var body: some View {
        Slider(value: Binding(get: { edit.preview ?? rate }, set: { newRate in
            edit.change(newRate) { rate = $0 }
        }), in: 0...1, onEditingChanged: { editing in
            if editing { edit.begin(rate) } else { finish() }
        })
        .onDisappear { finish() }
    }

    private func finish() {
        edit.finish(rate) { rate = $0 }
    }
}
