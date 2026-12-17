import CoreGraphics
import Foundation
import MetalKit

/// Coalesces rapid redraw requests from background frame threads onto one
/// scheduled flush so bursts of dirty rects trigger a single display pass.
final class RedrawCoalescer: @unchecked Sendable {
    private let lock = NSLock()
    private var queued = false
    private let schedule: (@escaping () -> Void) -> Void

    init(schedule: @escaping (@escaping () -> Void) -> Void = { work in DispatchQueue.main.async { work() } }) {
        self.schedule = schedule
    }

    /// Requests a flush. Returns `true` if a new flush was scheduled, `false` if one was already pending.
    @discardableResult
    func request(_ flush: @escaping () -> Void) -> Bool {
        lock.lock()
        let alreadyQueued = queued
        queued = true
        lock.unlock()
        if alreadyQueued { return false }
        schedule { [weak self] in
            guard let self else { return }
            self.lock.lock()
            self.queued = false
            self.lock.unlock()
            flush()
        }
        return true
    }
}

/// Owns Metal GPU resources, the backing remote-desktop texture, view registration,
/// coalesced redraw scheduling, and `MTKViewDelegate` rendering.
final class MetalSurfaceRenderer: NSObject, MTKViewDelegate, @unchecked Sendable {
    /// The session's primary Metal view (e.g. keyboard focus on iPad); Separate Windows adds more.
    private(set) weak var primaryView: MTKView?
    private let views = NSHashTable<MTKView>.weakObjects()

    /// Pixels shown by the primary view (Separate Windows on Mac, zoom on iOS).
    /// Views conforming to `DesktopCropProviding` with a non-nil `ownCrop` override this.
    var primaryCrop: CGRect? {
        didSet { setNeedsDisplay() }
    }

    private let device: MTLDevice?
    private let queue: MTLCommandQueue?
    private lazy var pipeline: MTLRenderPipelineState? = makePipeline()
    private let lock = NSLock()
    private var texture: MTLTexture?
    private var _remoteSize = CGSize(width: 0, height: 0)
    private let redrawCoalescer: RedrawCoalescer

    var remoteSize: CGSize {
        lock.lock()
        defer { lock.unlock() }
        return _remoteSize
    }

    init(
        device: MTLDevice? = MTLCreateSystemDefaultDevice(),
        redrawCoalescer: RedrawCoalescer = RedrawCoalescer()
    ) {
        self.device = device
        self.queue = device?.makeCommandQueue()
        self.redrawCoalescer = redrawCoalescer
        super.init()
    }

    // MARK: Frame updates (background thread)

    func resized(width: UInt32, height: UInt32) {
        let t: MTLTexture?
        if width > 0, height > 0, let device {
            let d = MTLTextureDescriptor.texture2DDescriptor(
                pixelFormat: .bgra8Unorm,
                width: Int(width),
                height: Int(height),
                mipmapped: false
            )
            d.usage = [.shaderRead]
            #if os(macOS)
            d.storageMode = .managed
            #else
            d.storageMode = .shared
            #endif
            t = device.makeTexture(descriptor: d)
        } else {
            t = nil
        }
        lock.lock()
        texture = t
        _remoteSize = CGSize(width: Int(width), height: Int(height))
        lock.unlock()
        redraw()
        #if os(iOS)
        // The iPhone's pointer is placed from the picture's size.
        DispatchQueue.main.async { [weak self] in
            for v in self?.views.allObjects ?? [] {
                v.setNeedsLayout()
            }
        }
        #endif
    }

    func frame(x: UInt32, y: UInt32, w: UInt32, h: UInt32, bgra: Data) {
        lock.lock()
        if let t = texture,
           Self.canUploadRegion(
               x: x,
               y: y,
               width: w,
               height: h,
               textureWidth: t.width,
               textureHeight: t.height,
               byteCount: bgra.count
           ) {
            bgra.withUnsafeBytes { p in
                guard let base = p.baseAddress else { return }
                t.replace(
                    region: MTLRegionMake2D(Int(x), Int(y), Int(w), Int(h)),
                    mipmapLevel: 0,
                    withBytes: base,
                    bytesPerRow: Int(w) * 4
                )
            }
        }
        lock.unlock()
        redraw()
    }

    func frameInPlace(x: UInt32, y: UInt32, w: UInt32, h: UInt32, address: UInt64, stride: UInt32) {
        // The core's own picture memory, valid only during this call: straight into the texture.
        guard let p = UnsafeRawPointer(bitPattern: UInt(address)) else { return }
        lock.lock()
        if let t = texture,
           Self.canUploadRegion(
               x: x,
               y: y,
               width: w,
               height: h,
               textureWidth: t.width,
               textureHeight: t.height,
               bytesPerRow: Int(stride)
           ) {
            t.replace(
                region: MTLRegionMake2D(Int(x), Int(y), Int(w), Int(h)),
                mipmapLevel: 0,
                withBytes: p,
                bytesPerRow: Int(stride)
            )
        }
        lock.unlock()
        redraw()
    }

    // MARK: View configuration and redraw scheduling

    /// Configures `view` for on-demand Metal drawing and registers it with this renderer.
    /// `primary`: the session's own view (not a Separate Windows window).
    func configure(_ view: MTKView, primary: Bool = true) {
        view.device = device
        view.colorPixelFormat = .bgra8Unorm
        view.clearColor = MTLClearColor(red: 0.08, green: 0.08, blue: 0.09, alpha: 1)
        view.isPaused = true
        view.enableSetNeedsDisplay = true
        view.delegate = self
        views.add(view)
        if primary { primaryView = view }
    }

    func setNeedsDisplay() {
        redraw()
    }

    func redraw() {
        redrawCoalescer.request { [weak self] in
            self?.markViewsNeedDisplay()
        }
    }

    private func markViewsNeedDisplay() {
        for v in views.allObjects {
            #if os(macOS)
            v.needsDisplay = true
            #else
            v.setNeedsDisplay()
            #endif
        }
    }

    // MARK: Pure crop, projection, and upload validation helpers

    /// The part of the remote picture (pixels) a view shows: its own (`DesktopCropProviding.ownCrop`),
    /// else `primaryCrop`, else the full `remoteSize`.
    func effectiveCrop(for view: AnyObject?) -> CGRect {
        DesktopViewport.effectiveCrop(
            remoteSize: remoteSize,
            overrideCrop: (view as? DesktopCropProviding)?.ownCrop,
            primaryCrop: primaryCrop
        )
    }

    /// Resolves the effective crop and UV/NDC projection for `view` against `textureSize` and `drawableSize`.
    static func projection(
        for view: AnyObject?,
        primaryCrop: CGRect?,
        textureSize: CGSize,
        drawableSize: CGSize
    ) -> DesktopProjection? {
        let crop = DesktopViewport.effectiveCrop(
            remoteSize: textureSize,
            overrideCrop: (view as? DesktopCropProviding)?.ownCrop,
            primaryCrop: primaryCrop
        )
        return DesktopViewport.projection(
            crop: crop,
            textureSize: textureSize,
            drawableSize: drawableSize
        )
    }

    /// Validates that a dirty rect fits inside the active BGRA8 texture and satisfies
    /// minimum stride and byte count requirements before uploading.
    static func canUploadRegion(
        x: UInt32,
        y: UInt32,
        width: UInt32,
        height: UInt32,
        textureWidth: Int,
        textureHeight: Int,
        byteCount: Int? = nil,
        bytesPerRow: Int? = nil
    ) -> Bool {
        guard width > 0, height > 0, textureWidth > 0, textureHeight > 0 else { return false }
        let endX = Int(x) + Int(width)
        let endY = Int(y) + Int(height)
        guard endX <= textureWidth, endY <= textureHeight else { return false }
        let minRowBytes = Int(width) * 4
        if let bytesPerRow, bytesPerRow < minRowBytes { return false }
        if let byteCount {
            let rowBytes = bytesPerRow ?? minRowBytes
            let required = rowBytes * Int(height)
            guard byteCount >= required else { return false }
        }
        return true
    }

    // MARK: Metal pipeline and MTKViewDelegate

    private func makePipeline() -> MTLRenderPipelineState? {
        guard let device else { return nil }
        let src = """
        #include <metal_stdlib>
        using namespace metal;
        struct V { float4 pos [[position]]; float2 uv; };
        vertex V vmain(uint vid [[vertex_id]], constant float4 &r [[buffer(0)]], constant float4 &u [[buffer(1)]]) {
            float2 q = float2(vid & 1, vid >> 1);
            V o; o.pos = float4(r.x + q.x * r.z, r.y + q.y * r.w, 0, 1);
            o.uv = float2(u.x + q.x * u.z, u.y + (1 - q.y) * u.w); return o;
        }
        fragment float4 fmain(V in [[stage_in]], texture2d<float> t [[texture(0)]]) {
            constexpr sampler s(filter::linear);
            return float4(t.sample(s, in.uv).rgb, 1);
        }
        """
        let lib = try! device.makeLibrary(source: src, options: nil)
        let d = MTLRenderPipelineDescriptor()
        d.vertexFunction = lib.makeFunction(name: "vmain")
        d.fragmentFunction = lib.makeFunction(name: "fmain")
        d.colorAttachments[0].pixelFormat = .bgra8Unorm
        return try! device.makeRenderPipelineState(descriptor: d)
    }

    func mtkView(_ view: MTKView, drawableSizeWillChange size: CGSize) {}

    func draw(in view: MTKView) {
        guard let queue,
              let pass = view.currentRenderPassDescriptor,
              let drawable = view.currentDrawable,
              let cb = queue.makeCommandBuffer(),
              let enc = cb.makeRenderCommandEncoder(descriptor: pass) else { return }
        lock.lock()
        let tex = texture
        lock.unlock()
        if let tex, let pipeline {
            let textureSize = CGSize(width: tex.width, height: tex.height)
            if let projection = Self.projection(
                for: view,
                primaryCrop: primaryCrop,
                textureSize: textureSize,
                drawableSize: view.drawableSize
            ) {
                var r = projection.ndcRect
                var u = projection.uvRect
                enc.setRenderPipelineState(pipeline)
                enc.setVertexBytes(&r, length: MemoryLayout<SIMD4<Float>>.size, index: 0)
                enc.setVertexBytes(&u, length: MemoryLayout<SIMD4<Float>>.size, index: 1)
                enc.setFragmentTexture(tex, index: 0)
                enc.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
            }
        }
        enc.endEncoding()
        cb.present(drawable)
        cb.commit()
    }
}
