import SwiftUI

/// "Nothing here" screens: the system's ContentUnavailableView where there is one
/// (macOS 14, iOS 17), the same layout built by hand on macOS 13.
struct EmptyState<L: View, D: View, A: View>: View {
    private let label: L, description: D, actions: A

    init(@ViewBuilder label: () -> L, @ViewBuilder description: () -> D, @ViewBuilder actions: () -> A) {
        self.label = label(); self.description = description(); self.actions = actions()
    }

    var body: some View {
        if #available(macOS 14, iOS 17, *) {
            ContentUnavailableView { label } description: { description } actions: { actions }
        } else {
            VStack(spacing: 12) {
                label
                    .labelStyle(EmptyStateLabel())
                description
                    .font(.callout)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                actions
                    .padding(.top, 4)
            }
            .padding(40)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }
}

extension EmptyState where D == EmptyView {
    init(@ViewBuilder label: () -> L, @ViewBuilder actions: () -> A) {
        self.init(label: label, description: { EmptyView() }, actions: actions)
    }
}

extension EmptyState where L == Label<Text, Image>, D == Text, A == EmptyView {
    init(_ title: String, systemImage: String, description: Text) {
        self.init(label: { Label(title, systemImage: systemImage) }, description: { description }, actions: { EmptyView() })
    }
}

/// The big grey symbol over a bold title, as ContentUnavailableView draws its label.
private struct EmptyStateLabel: LabelStyle {
    func makeBody(configuration: Configuration) -> some View {
        VStack(spacing: 10) {
            configuration.icon
                .font(.system(size: 44))
                .foregroundStyle(.secondary)
            configuration.title
                .font(.title2.bold())
        }
    }
}

extension View {
    /// `onChange` with only the new value, which macOS 13 has too (14 changed its form).
    @ViewBuilder func onChangeOf<V: Equatable>(_ value: V, perform: @escaping (V) -> Void) -> some View {
        if #available(macOS 14, iOS 17, *) {
            onChange(of: value) { _, new in perform(new) }
        } else {
            onChange(of: value, perform: perform)
        }
    }
}
