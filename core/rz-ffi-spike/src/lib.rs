//! Spike S4: Rust writes decoded pixels straight into memory owned by Swift
//! (a shared MTLBuffer), so no copy is needed between the decoder and the GPU.

/// Writes a damage rectangle of BGRX pixels into `buf` (row pitch `stride` bytes),
/// standing in for a decoder. Pixel values change with `frame` so writes can't be skipped.
///
/// # Safety
/// `buf` must point to at least `stride * (y + h)` writable bytes and `x + w`
/// pixels must fit in `stride`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rz_write_rect(
    buf: *mut u8,
    stride: usize,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    frame: u32,
) {
    let (x, y, w, h) = (x as usize, y as usize, w as usize, h as usize);
    for r in 0..h {
        let row = unsafe {
            std::slice::from_raw_parts_mut(buf.add((y + r) * stride + x * 4) as *mut u32, w)
        };
        let v = 0xff00_0000 | (frame.wrapping_mul(2_654_435_761) ^ (r as u32 * 0x0101)) & 0x00ff_ffff;
        row.fill(v);
    }
}
