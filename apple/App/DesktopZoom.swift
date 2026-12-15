#if os(iOS)
import SwiftUI

/// The picture and the local gestures share the same bounds, even in full
/// screen. Only the buttons need to stay clear of the camera and status bar.
struct ZoomableDesktop: View {
    let controller: DesktopController
    let active: Bool
    let immersive: Bool
    @Binding var adjustingZoom: Bool
    @State private var scale: CGFloat = 1

    private var desktop: DesktopMTKView? { controller.view as? DesktopMTKView }

    var body: some View {
        ZStack(alignment: .top) {
            DesktopHostView(controller: controller, active: active, adjustingZoom: adjustingZoom)
                .overlay {
                    if adjustingZoom { ZoomSurface(adjust: adjust) }
                }
                .ignoresSafeArea(edges: immersive ? .all : [.bottom, .trailing])
            if adjustingZoom {
                controls.onAppear { scale = controller.viewport.scale }
            }
        }
    }

    private var controls: some View {
        VStack(spacing: 4) {
            HStack(spacing: 0) {
                step("Zoom Out", "minus", by: 0.5).disabled(scale <= 1)
                Text("\(scale, specifier: "%.1f")×")
                    .monospacedDigit()
                    .frame(minWidth: 44)
                    .accessibilityLabel("Zoom")
                    .accessibilityValue("\(scale, specifier: "%.1f") times")
                step("Zoom In", "plus", by: 2).disabled(scale >= DesktopViewport.maximumScale)
                Divider().frame(height: 20)
                Button {
                    desktop?.fitDesktop()
                    adjustingZoom = false
                } label: {
                    Text("Fit").frame(minWidth: 48, minHeight: 44).contentShape(Rectangle())
                }
                .accessibilityLabel("Fit Desktop")
                Button { adjustingZoom = false } label: {
                    Text("Done").fontWeight(.semibold)
                        .frame(minWidth: 54, minHeight: 44).contentShape(Rectangle())
                }
                .accessibilityHint("Resume control at this zoom level")
            }
            .font(.subheadline)
            .padding(.horizontal, 5)
            .background(.regularMaterial, in: Capsule())
            if scale == 1 {
                Text("Pinch to zoom · Drag to pan")
                    .font(.caption)
                    .padding(.horizontal, 10).padding(.vertical, 5)
                    .background(.regularMaterial, in: Capsule())
                    .allowsHitTesting(false)
            }
        }
        .padding(.top, 8)
    }

    private func step(_ title: String, _ icon: String, by factor: CGFloat) -> some View {
        Button {
            guard let v = desktop else { return }
            let middle = CGPoint(x: v.bounds.midX, y: v.bounds.midY)
            adjust(by: factor, from: middle, to: middle)
        } label: {
            Image(systemName: icon).frame(width: 44, height: 44).contentShape(Rectangle())
        }
        .accessibilityLabel(title)
    }

    private func adjust(by factor: CGFloat, from start: CGPoint, to end: CGPoint) {
        guard let v = desktop else { return }
        v.adjustZoom(by: factor, from: start, to: end)
        scale = controller.viewport.scale
    }
}

/// A sibling of the disabled Metal view. The recognizers never share touches
/// with the remote trackpad, mouse buttons or scroll wheel.
private struct ZoomSurface: UIViewRepresentable {
    let adjust: (CGFloat, CGPoint, CGPoint) -> Void

    func makeUIView(context: Context) -> Surface {
        let v = Surface()
        v.isMultipleTouchEnabled = true
        v.isAccessibilityElement = true
        v.accessibilityLabel = "Zoom Area"
        v.accessibilityHint = "Pinch to zoom or drag to pan the desktop"
        let pinch = UIPinchGestureRecognizer(target: v, action: #selector(Surface.pinch(_:)))
        let pan = UIPanGestureRecognizer(target: v, action: #selector(Surface.pan(_:)))
        pinch.delegate = v
        v.addGestureRecognizer(pinch)
        v.addGestureRecognizer(pan)
        return v
    }

    func updateUIView(_ v: Surface, context: Context) { v.adjust = adjust }

    final class Surface: UIView, UIGestureRecognizerDelegate {
        var adjust: ((CGFloat, CGPoint, CGPoint) -> Void)?

        func gestureRecognizer(_ gestureRecognizer: UIGestureRecognizer,
                               shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer) -> Bool {
            other.view === self
        }

        @objc func pinch(_ g: UIPinchGestureRecognizer) {
            guard g.state == .began || g.state == .changed else { return }
            let anchor = g.location(in: self)
            adjust?(g.scale, anchor, anchor)
            g.scale = 1
        }

        @objc func pan(_ g: UIPanGestureRecognizer) {
            guard g.state == .began || g.state == .changed else { return }
            let p = g.location(in: self), d = g.translation(in: self)
            adjust?(1, CGPoint(x: p.x - d.x, y: p.y - d.y), p)
            g.setTranslation(.zero, in: self)
        }
    }
}
#endif
