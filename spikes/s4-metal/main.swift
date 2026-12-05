// Spike S4: measure the Rust -> Metal frame path.
//
// Path A (zero-copy): Rust writes into a shared MTLBuffer; a texture views that
//   buffer directly; the GPU reads it (blit into a private texture, as a renderer would sample it).
// Path B (one copy): Rust writes into its own memory; Swift uploads it with
//   MTLTexture.replace(region:), as a naive integration would.

import Foundation
import Metal

let dev = MTLCreateSystemDefaultDevice()!
let queue = dev.makeCommandQueue()!
print("GPU: \(dev.name)")

func ms(_ t: UInt64) -> Double { Double(t) / 1_000_000 }

struct Result { var cpu = 0.0, gpu = 0.0, total = 0.0 }

func run(w: Int, h: Int, damage: Double, frames: Int, zeroCopy: Bool) -> Result {
    let align = dev.minimumLinearTextureAlignment(for: .bgra8Unorm)
    let bpr = ((w * 4 + align - 1) / align) * align
    let desc = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .bgra8Unorm, width: w, height: h, mipmapped: false)
    desc.storageMode = .shared
    desc.usage = [.shaderRead]

    // Double-buffered so Rust never writes into a frame the GPU is still reading.
    var buffers: [MTLBuffer] = []
    var srcTex: [MTLTexture] = []
    var rustMem: [UnsafeMutableRawPointer] = []
    for _ in 0..<2 {
        let b = dev.makeBuffer(length: bpr * h, options: .storageModeShared)!
        buffers.append(b)
        if zeroCopy {
            srcTex.append(b.makeTexture(descriptor: desc, offset: 0, bytesPerRow: bpr)!)
        } else {
            srcTex.append(dev.makeTexture(descriptor: desc)!)
            rustMem.append(UnsafeMutableRawPointer.allocate(byteCount: bpr * h, alignment: 64))
        }
    }
    let dstDesc = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .bgra8Unorm, width: w, height: h, mipmapped: false)
    dstDesc.storageMode = .private
    dstDesc.usage = [.shaderRead, .renderTarget]
    let dst = dev.makeTexture(descriptor: dstDesc)!

    let dh = max(1, Int(Double(h) * damage))
    var r = Result()
    var pending: MTLCommandBuffer?
    let start = DispatchTime.now().uptimeNanoseconds
    for f in 0..<frames {
        let i = f % 2
        let y = (f * 37) % (h - dh + 1)
        let c0 = DispatchTime.now().uptimeNanoseconds
        if zeroCopy {
            rz_write_rect(buffers[i].contents().assumingMemoryBound(to: UInt8.self), bpr, 0, UInt32(y), UInt32(w), UInt32(dh), UInt32(f))
        } else {
            let p = rustMem[i].assumingMemoryBound(to: UInt8.self)
            rz_write_rect(p, bpr, 0, UInt32(y), UInt32(w), UInt32(dh), UInt32(f))
            srcTex[i].replace(region: MTLRegionMake2D(0, y, w, dh), mipmapLevel: 0,
                              withBytes: p.advanced(by: y * bpr), bytesPerRow: bpr)
        }
        let c1 = DispatchTime.now().uptimeNanoseconds
        r.cpu += ms(c1 - c0)

        pending?.waitUntilCompleted() // keep at most one frame in flight
        let cb = queue.makeCommandBuffer()!
        let blit = cb.makeBlitCommandEncoder()!
        blit.copy(from: srcTex[i], sourceSlice: 0, sourceLevel: 0,
                  sourceOrigin: MTLOrigin(x: 0, y: y, z: 0), sourceSize: MTLSize(width: w, height: dh, depth: 1),
                  to: dst, destinationSlice: 0, destinationLevel: 0, destinationOrigin: MTLOrigin(x: 0, y: y, z: 0))
        blit.endEncoding()
        cb.addCompletedHandler { _ in }
        cb.commit()
        pending = cb
    }
    pending?.waitUntilCompleted()
    r.total = ms(DispatchTime.now().uptimeNanoseconds - start)
    for p in rustMem { p.deallocate() }
    return r
}

let frames = 300
print("frames per case: \(frames); times are per frame; fps = whole pipeline")
print(String(format: "%-11@ %-8@ %-10@ %9@ %9@", "size" as NSString, "damage" as NSString, "path" as NSString, "cpu ms" as NSString, "fps" as NSString))
for (w, h, label) in [(3840, 2160, "4K"), (5120, 2880, "5K"), (2732, 2048, "iPad 12.9")] {
    for damage in [1.0, 0.25, 0.05] {
        for zc in [true, false] {
            _ = run(w: w, h: h, damage: damage, frames: 10, zeroCopy: zc) // warm-up
            let r = run(w: w, h: h, damage: damage, frames: frames, zeroCopy: zc)
            print(String(format: "%-11@ %-8@ %-10@ %9.2f %9.0f",
                         label as NSString, "\(Int(damage * 100))%" as NSString,
                         (zc ? "zero-copy" : "copy") as NSString,
                         r.cpu / Double(frames), Double(frames) / (r.total / 1000)))
        }
    }
}
