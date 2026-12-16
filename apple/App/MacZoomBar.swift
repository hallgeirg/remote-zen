#if os(macOS)
import SwiftUI

/// The main window and each separate display have independent local crops.
final class MacDesktopZoom: ObservableObject {
    @Published var viewport = DesktopViewport()
    @Published var editing = false
}

struct MacZoomBar: View {
    let controller: DesktopController
    @ObservedObject var zoom: MacDesktopZoom

    private var display: DesktopMTKView? { controller.view as? DesktopMTKView }

    var body: some View {
        HStack(spacing: 8) {
            if zoom.editing {
                step("Zoom Out", "minus", 0.5).disabled(zoom.viewport.scale <= 1)
                Text("\(zoom.viewport.scale, specifier: "%.1f")×")
                    .monospacedDigit().frame(minWidth: 40)
                step("Zoom In", "plus", 2).disabled(zoom.viewport.scale >= DesktopViewport.maximumScale)
                Divider().frame(height: 16)
                Button("Fit") {
                    zoom.viewport = DesktopViewport()
                    display?.needsDisplay = true
                    zoom.editing = false
                }
                Button("Done") { zoom.editing = false }.fontWeight(.semibold)
            } else {
                Button {
                    if controller.buttons == 0 { zoom.editing = true }
                } label: {
                    Image(systemName: "plus.magnifyingglass")
                    if zoom.viewport.scale > 1 { Text("\(zoom.viewport.scale, specifier: "%.1f")×").monospacedDigit() }
                }
                .accessibilityLabel("Zoom Desktop")
                .help("Pinch to zoom, or click to zoom and pan locally")
            }
        }
        .buttonStyle(.borderless)
        .padding(.horizontal, 12)
        .frame(height: 34)
        .background(.regularMaterial, in: Capsule())
        .help("Drag or scroll to pan. Done resumes remote control.")
    }

    private func step(_ title: String, _ symbol: String, _ factor: CGFloat) -> some View {
        Button {
            guard let v = display else { return }
            v.changeZoom(factor, at: CGPoint(x: v.bounds.midX, y: v.bounds.midY))
        } label: { Image(systemName: symbol).frame(width: 24, height: 24) }
        .accessibilityLabel(Text(title))
    }
}
#endif
