//! H.264 decoding with Apple's VideoToolbox (the hardware video decoder on Macs,
//! iPhones and iPads), for the RDP graphics pipeline's AVC420/AVC444 modes and for
//! TailRemote's video.
//!
//! IronRDP hands over each picture as an Annex B byte stream (or AVC length
//! prefixed); this keeps the latest SPS/PPS, (re)creates the decompression
//! session when they change, decodes synchronously and returns the YUV 4:2:0
//! planes, which IronRDP converts with the colour transform MS-RDPEGFX specifies.
//! For ordinary video, [`VtDecoder::new_bgra`] has VideoToolbox convert instead, by
//! the colours the stream itself declares.

#![allow(non_upper_case_globals, non_snake_case)]

use ironrdp_egfx::decode::{DecodedFrame, DecoderError, DecoderResult, H264Decoder, Yuv420Frame};
use std::ffi::c_void;
use std::ptr::{self, null, null_mut};

type OSStatus = i32;
type CFTypeRef = *const c_void;
type CFAllocatorRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFStringRef = *const c_void;
type CMFormatDescriptionRef = *mut c_void;
type CMBlockBufferRef = *mut c_void;
type CMSampleBufferRef = *mut c_void;
type CVImageBufferRef = *mut c_void;
type VTDecompressionSessionRef = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

type OutputCallback = extern "C" fn(*mut c_void, *mut c_void, OSStatus, u32, CVImageBufferRef, CMTime, CMTime);

#[repr(C)]
struct VTDecompressionOutputCallbackRecord {
    callback: OutputCallback,
    refcon: *mut c_void,
}

#[repr(C)]
struct CFDictionaryKeyCallBacks([usize; 6]);
#[repr(C)]
struct CFDictionaryValueCallBacks([usize; 5]);

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    fn CFNumberCreate(alloc: CFAllocatorRef, the_type: isize, value: *const c_void) -> CFTypeRef;
    fn CFDictionaryCreate(
        alloc: CFAllocatorRef,
        keys: *const CFTypeRef,
        values: *const CFTypeRef,
        n: isize,
        kcb: *const CFDictionaryKeyCallBacks,
        vcb: *const CFDictionaryValueCallBacks,
    ) -> CFDictionaryRef;
    static kCFTypeDictionaryKeyCallBacks: CFDictionaryKeyCallBacks;
    static kCFTypeDictionaryValueCallBacks: CFDictionaryValueCallBacks;
    static kCFBooleanTrue: CFTypeRef;
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    fn CMVideoFormatDescriptionCreateFromH264ParameterSets(
        alloc: CFAllocatorRef,
        count: usize,
        pointers: *const *const u8,
        sizes: *const usize,
        nal_header_len: i32,
        out: *mut CMFormatDescriptionRef,
    ) -> OSStatus;
    fn CMBlockBufferCreateWithMemoryBlock(
        alloc: CFAllocatorRef,
        memory: *mut c_void,
        len: usize,
        block_alloc: CFAllocatorRef,
        custom: *const c_void,
        offset: usize,
        data_len: usize,
        flags: u32,
        out: *mut CMBlockBufferRef,
    ) -> OSStatus;
    fn CMBlockBufferReplaceDataBytes(src: *const c_void, dest: CMBlockBufferRef, offset: usize, len: usize) -> OSStatus;
    fn CMSampleBufferCreateReady(
        alloc: CFAllocatorRef,
        data: CMBlockBufferRef,
        format: CMFormatDescriptionRef,
        num_samples: isize,
        num_timing: isize,
        timing: *const c_void,
        num_sizes: isize,
        sizes: *const usize,
        out: *mut CMSampleBufferRef,
    ) -> OSStatus;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    static kCVPixelBufferPixelFormatTypeKey: CFStringRef;
    fn CVPixelBufferLockBaseAddress(pb: CVImageBufferRef, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(pb: CVImageBufferRef, flags: u64) -> i32;
    fn CVPixelBufferGetWidth(pb: CVImageBufferRef) -> usize;
    fn CVPixelBufferGetHeight(pb: CVImageBufferRef) -> usize;
    fn CVPixelBufferGetPixelFormatType(pb: CVImageBufferRef) -> u32;
    fn CVPixelBufferGetBaseAddress(pb: CVImageBufferRef) -> *const u8;
    fn CVPixelBufferGetBytesPerRow(pb: CVImageBufferRef) -> usize;
    fn CVPixelBufferGetBaseAddressOfPlane(pb: CVImageBufferRef, plane: usize) -> *const u8;
    fn CVPixelBufferGetBytesPerRowOfPlane(pb: CVImageBufferRef, plane: usize) -> usize;
}

#[link(name = "VideoToolbox", kind = "framework")]
unsafe extern "C" {
    fn VTDecompressionSessionCreate(
        alloc: CFAllocatorRef,
        format: CMFormatDescriptionRef,
        decoder_spec: CFDictionaryRef,
        image_attrs: CFDictionaryRef,
        callback: *const VTDecompressionOutputCallbackRecord,
        out: *mut VTDecompressionSessionRef,
    ) -> OSStatus;
    fn VTDecompressionSessionDecodeFrame(
        session: VTDecompressionSessionRef,
        sample: CMSampleBufferRef,
        flags: u32,
        frame_refcon: *mut c_void,
        info_out: *mut u32,
    ) -> OSStatus;
    fn VTDecompressionSessionInvalidate(session: VTDecompressionSessionRef);
    fn VTSessionSetProperty(session: *mut c_void, key: CFStringRef, value: CFTypeRef) -> OSStatus;
    static kVTDecompressionPropertyKey_RealTime: CFStringRef;
}

/// 'NV12', full range: luma plane + interleaved CbCr plane.
const PIXEL_420F: u32 = u32::from_be_bytes(*b"420f");
const PIXEL_420V: u32 = u32::from_be_bytes(*b"420v");
const PIXEL_BGRA: u32 = u32::from_be_bytes(*b"BGRA");
const kCFNumberSInt32Type: isize = 3;
const kCMBlockBufferAssureMemoryNowFlag: u32 = 1;
const kCVPixelBufferLock_ReadOnly: u64 = 1;

/// Where the output callback leaves the picture (synchronous decoding: it runs
/// before VTDecompressionSessionDecodeFrame returns).
struct Slot {
    status: OSStatus,
    image: CVImageBufferRef,
}

extern "C" fn on_output(refcon: *mut c_void, _: *mut c_void, status: OSStatus, _: u32, image: CVImageBufferRef, _: CMTime, _: CMTime) {
    // SAFETY: refcon is the Box<Slot> owned by the decoder, alive for the session.
    let slot = unsafe { &mut *(refcon as *mut Slot) };
    slot.status = status;
    if !slot.image.is_null() {
        unsafe { CFRelease(slot.image) };
        slot.image = null_mut();
    }
    if !image.is_null() {
        slot.image = unsafe { CFRetain(image) } as CVImageBufferRef;
    }
}

/// Gets a picture: width, height, BGRA and bytes per row.
type ShowPicture<'a> = dyn FnMut(u32, u32, &[u8], usize) + 'a;

pub struct VtDecoder {
    /// What VideoToolbox hands back: `PIXEL_420F` or `PIXEL_BGRA`.
    output: u32,
    sps: Vec<u8>,
    pps: Vec<u8>,
    format: CMFormatDescriptionRef,
    session: VTDecompressionSessionRef,
    slot: Box<Slot>,
}

// The VideoToolbox objects are only used from the thread that owns the decoder.
unsafe impl Send for VtDecoder {}

impl VtDecoder {
    pub(crate) fn new() -> Self {
        Self::with_output(PIXEL_420F)
    }

    /// A decoder for [`Self::decode_bgra`].
    pub fn new_bgra() -> Self {
        Self::with_output(PIXEL_BGRA)
    }

    fn with_output(output: u32) -> Self {
        VtDecoder { output, sps: vec![], pps: vec![], format: null_mut(), session: null_mut(), slot: Box::new(Slot { status: 0, image: null_mut() }) }
    }

    fn drop_session(&mut self) {
        unsafe {
            if !self.session.is_null() {
                VTDecompressionSessionInvalidate(self.session);
                CFRelease(self.session);
                self.session = null_mut();
            }
            if !self.format.is_null() {
                CFRelease(self.format);
                self.format = null_mut();
            }
        }
    }

    fn make_session(&mut self) -> DecoderResult<()> {
        self.drop_session();
        unsafe {
            let ptrs = [self.sps.as_ptr(), self.pps.as_ptr()];
            let sizes = [self.sps.len(), self.pps.len()];
            let st = CMVideoFormatDescriptionCreateFromH264ParameterSets(null(), 2, ptrs.as_ptr(), sizes.as_ptr(), 4, &mut self.format);
            if st != 0 {
                return Err(DecoderError::msg(format!("H.264 parameter sets refused ({st})")));
            }
            let fmt = self.output as i32;
            let num = CFNumberCreate(null(), kCFNumberSInt32Type, &fmt as *const i32 as *const c_void);
            let keys = [kCVPixelBufferPixelFormatTypeKey];
            let values = [num];
            let attrs = CFDictionaryCreate(null(), keys.as_ptr(), values.as_ptr(), 1, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
            CFRelease(num);
            let record = VTDecompressionOutputCallbackRecord { callback: on_output, refcon: &mut *self.slot as *mut Slot as *mut c_void };
            let st = VTDecompressionSessionCreate(null(), self.format, null(), attrs, &record, &mut self.session);
            CFRelease(attrs);
            if st != 0 {
                self.session = null_mut();
                return Err(DecoderError::msg(format!("no H.264 decoder session ({st})")));
            }
            // A live screen, not a film: decode each picture as soon as it arrives.
            VTSessionSetProperty(self.session, kVTDecompressionPropertyKey_RealTime, kCFBooleanTrue);
        }
        Ok(())
    }

    /// Decodes one access unit and returns the picture's planes.
    fn decode_planes(&mut self, data: &[u8]) -> DecoderResult<Yuv420Frame> {
        let picture = self.decode_picture(data)?;
        // SAFETY: a decoded pixel buffer, held by `picture`.
        unsafe { read_planes(picture.0) }
    }

    /// Decodes one access unit and lends the picture to `show`. Without `show` it
    /// is only decoded, for the ones after it.
    pub fn decode_bgra(&mut self, data: &[u8], show: Option<&mut ShowPicture<'_>>) -> DecoderResult<()> {
        let picture = self.decode_picture(data)?;
        let Some(show) = show else { return Ok(()) };
        let pb = picture.0;
        // SAFETY: the buffer is held by `picture` and stays locked while it is read.
        unsafe {
            let fmt = CVPixelBufferGetPixelFormatType(pb);
            if fmt != PIXEL_BGRA {
                return Err(DecoderError::msg(format!("unexpected pixel format {fmt:#x}")));
            }
            let st = CVPixelBufferLockBaseAddress(pb, kCVPixelBuffer_Lock_ReadOnly);
            if st != 0 {
                return Err(DecoderError::msg(format!("no access to the picture ({st})")));
            }
            let (w, h, stride) = (CVPixelBufferGetWidth(pb), CVPixelBufferGetHeight(pb), CVPixelBufferGetBytesPerRow(pb));
            let base = CVPixelBufferGetBaseAddress(pb);
            if !base.is_null() && w > 0 && h > 0 {
                show(w as u32, h as u32, std::slice::from_raw_parts(base, (h - 1) * stride + w * 4), stride);
            }
            CVPixelBufferUnlockBaseAddress(pb, kCVPixelBuffer_Lock_ReadOnly);
        }
        Ok(())
    }

    fn decode_picture(&mut self, data: &[u8]) -> DecoderResult<Picture> {
        let mut avcc = Vec::with_capacity(data.len() + 16);
        let (mut sps, mut pps) = (None, None);
        for nal in nal_units(data) {
            match nal.first().map(|b| b & 0x1f) {
                Some(7) => sps = Some(nal),
                Some(8) => pps = Some(nal),
                Some(9) | None => {}
                Some(_) => {
                    avcc.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                    avcc.extend_from_slice(nal);
                }
            }
        }
        let mut changed = false;
        if let Some(s) = sps.filter(|s| *s != self.sps.as_slice()) {
            self.sps = s.to_vec();
            changed = true;
        }
        if let Some(p) = pps.filter(|p| *p != self.pps.as_slice()) {
            self.pps = p.to_vec();
            changed = true;
        }
        if changed || self.session.is_null() {
            if self.sps.is_empty() || self.pps.is_empty() {
                return Err(DecoderError::msg("H.264 picture before its SPS/PPS"));
            }
            self.make_session()?;
        }
        if avcc.is_empty() {
            return Err(DecoderError::msg("H.264 access unit without a picture"));
        }

        unsafe {
            let mut block: CMBlockBufferRef = null_mut();
            let st = CMBlockBufferCreateWithMemoryBlock(null(), null_mut(), avcc.len(), null(), null(), 0, avcc.len(), kCMBlockBufferAssureMemoryNowFlag, &mut block);
            if st != 0 {
                return Err(DecoderError::msg(format!("CMBlockBuffer ({st})")));
            }
            CMBlockBufferReplaceDataBytes(avcc.as_ptr() as *const c_void, block, 0, avcc.len());
            let mut sample: CMSampleBufferRef = null_mut();
            let size = avcc.len();
            let st = CMSampleBufferCreateReady(null(), block, self.format, 1, 0, null(), 1, &size, &mut sample);
            CFRelease(block);
            if st != 0 {
                return Err(DecoderError::msg(format!("CMSampleBuffer ({st})")));
            }
            self.slot.status = 0;
            let mut info = 0u32;
            let st = VTDecompressionSessionDecodeFrame(self.session, sample, 0, null_mut(), &mut info);
            CFRelease(sample);
            if st != 0 {
                // A broken session (e.g. after the app was in the background) is rebuilt next time.
                self.drop_session();
                return Err(DecoderError::msg(format!("H.264 decode failed ({st})")));
            }
            if self.slot.status != 0 || self.slot.image.is_null() {
                return Err(DecoderError::msg(format!("H.264 decode gave no picture ({})", self.slot.status)));
            }
            Ok(Picture(std::mem::replace(&mut self.slot.image, null_mut())))
        }
    }
}

/// A decoded picture this side holds a reference to.
struct Picture(CVImageBufferRef);

impl Drop for Picture {
    fn drop(&mut self) {
        // SAFETY: retained by `on_output`, released once here.
        unsafe { CFRelease(self.0) };
    }
}

/// Copies an NV12 pixel buffer into separate Y, U and V planes.
unsafe fn read_planes(pb: CVImageBufferRef) -> DecoderResult<Yuv420Frame> {
    unsafe {
        let fmt = CVPixelBufferGetPixelFormatType(pb);
        if fmt != PIXEL_420F && fmt != PIXEL_420V {
            return Err(DecoderError::msg(format!("unexpected pixel format {fmt:#x}")));
        }
        CVPixelBufferLockBaseAddress(pb, kCVPixelBuffer_Lock_ReadOnly);
        let (w, h) = (CVPixelBufferGetWidth(pb), CVPixelBufferGetHeight(pb));
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let (ys, cs) = (CVPixelBufferGetBytesPerRowOfPlane(pb, 0), CVPixelBufferGetBytesPerRowOfPlane(pb, 1));
        let (yp, cp) = (CVPixelBufferGetBaseAddressOfPlane(pb, 0), CVPixelBufferGetBaseAddressOfPlane(pb, 1));
        let mut y = vec![0u8; w * h];
        for r in 0..h {
            ptr::copy_nonoverlapping(yp.add(r * ys), y.as_mut_ptr().add(r * w), w);
        }
        let (mut u, mut v) = (vec![0u8; cw * ch], vec![0u8; cw * ch]);
        for r in 0..ch {
            let row = std::slice::from_raw_parts(cp.add(r * cs), cw * 2);
            for (i, uv) in row.chunks_exact(2).enumerate() {
                u[r * cw + i] = uv[0];
                v[r * cw + i] = uv[1];
            }
        }
        CVPixelBufferUnlockBaseAddress(pb, kCVPixelBuffer_Lock_ReadOnly);
        Yuv420Frame::new(w as u16, h as u16, y, w, u, v, cw)
    }
}

const kCVPixelBuffer_Lock_ReadOnly: u64 = kCVPixelBufferLock_ReadOnly;

/// The NAL units of an Annex B stream (00 00 01 / 00 00 00 01 start codes), or
/// of an AVC stream with 4-byte big-endian lengths.
fn nal_units(data: &[u8]) -> Vec<&[u8]> {
    let annex_b = data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1]);
    let mut out = Vec::new();
    if !annex_b {
        let mut i = 0;
        while i + 4 <= data.len() {
            let n = u32::from_be_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]) as usize;
            i += 4;
            if i + n > data.len() {
                break;
            }
            out.push(&data[i..i + n]);
            i += n;
        }
        return out;
    }
    // Positions just after each start code.
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    for (k, &s) in starts.iter().enumerate() {
        let mut e = starts.get(k + 1).map_or(data.len(), |&n| n - 3);
        // A 4-byte start code leaves one more zero before it; trailing zeros are not part of the NAL.
        while e > s && data[e - 1] == 0 {
            e -= 1;
        }
        if e > s {
            out.push(&data[s..e]);
        }
    }
    out
}

impl Drop for VtDecoder {
    fn drop(&mut self) {
        self.drop_session();
        if !self.slot.image.is_null() {
            unsafe { CFRelease(self.slot.image) };
        }
    }
}

impl H264Decoder for VtDecoder {
    fn decode(&mut self, data: &[u8]) -> DecoderResult<DecodedFrame> {
        self.decode_planes(data).map(|f| f.to_rgba())
    }
    fn decode_yuv420(&mut self, data: &[u8]) -> DecoderResult<Yuv420Frame> {
        let t = std::time::Instant::now();
        let r = self.decode_planes(data);
        if std::env::var_os("RZ_VT_TRACE").is_some() {
            eprintln!("vt {} bytes -> {:?} in {:?}", data.len(), r.as_ref().map(|f| (f.width(), f.height())).map_err(|e| e.to_string()), t.elapsed());
        }
        r
    }
    fn supports_yuv420(&self) -> bool {
        true
    }
    fn reset(&mut self) {
        self.drop_session();
        self.sps.clear();
        self.pps.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::{VtDecoder, nal_units};

    #[test]
    fn splits_annex_b_and_avc() {
        let annex = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 4, 5];
        assert_eq!(nal_units(&annex), vec![&[0x67, 1, 2][..], &[0x68, 3][..], &[0x65, 4, 5][..]]);
        let avc = [0, 0, 0, 2, 0x67, 1, 0, 0, 0, 1, 0x68];
        assert_eq!(nal_units(&avc), vec![&[0x67, 1][..], &[0x68][..]]);
    }

    /// Two access units, 100x52 in BT.709: gray, then red and green over blue and
    /// white, coded as the difference from the first.
    fn two_pictures() -> [Vec<u8>; 2] {
        let nals = nal_units(include_bytes!("../testdata/two-pictures.h264"));
        let (second, first) = nals.split_last().unwrap();
        [first, &[*second]].map(|nals| nals.iter().flat_map(|n| [&[0, 0, 0, 1], *n].concat()).collect())
    }

    /// The middle of each quarter of the picture.
    const SPOTS: [(usize, usize); 4] = [(25, 13), (75, 13), (25, 39), (75, 39)];

    fn assert_close(got: &[[u8; 3]], want: [[u8; 3]; 4]) {
        assert_eq!(got.len(), 4);
        assert!(got.iter().flatten().zip(want.iter().flatten()).all(|(a, b)| a.abs_diff(*b) < 12), "{got:?}, not {want:?}");
    }

    #[test]
    fn decodes_to_bgra() {
        let [first, second] = two_pictures();
        let mut decoder = VtDecoder::new_bgra();
        decoder.decode_bgra(&first, None).unwrap();
        let mut shown = vec![];
        let mut show = |w: u32, h: u32, bgra: &[u8], stride: usize| {
            assert_eq!((w, h), (100, 52));
            shown = SPOTS.map(|(x, y)| bgra[y * stride + x * 4..][..3].try_into().unwrap()).to_vec();
        };
        decoder.decode_bgra(&second, Some(&mut show)).unwrap();
        assert_close(&shown, [[0, 0, 255], [0, 255, 0], [255, 0, 0], [255, 255, 255]]);
    }

    /// What RDP uses.
    #[test]
    fn decodes_to_planes() {
        let [first, second] = two_pictures();
        let mut decoder = VtDecoder::new();
        decoder.decode_planes(&first).unwrap();
        let f = decoder.decode_planes(&second).unwrap();
        assert_eq!((f.width(), f.height()), (100, 52));
        let at = |(x, y): (usize, usize)| {
            [f.luma_row(y).unwrap()[x], f.u_row(y / 2).unwrap()[x / 2], f.v_row(y / 2).unwrap()[x / 2]]
        };
        assert_close(&SPOTS.map(at), [[54, 99, 255], [182, 30, 12], [18, 255, 116], [255, 128, 128]]);
    }
}
