// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Ported to Rust from noVNC-ARD (https://github.com/davidarny/noVNC-ARD,
// ard/decoders/mvs*.js), MPL-2.0. This file stays under MPL-2.0.

//! Apple's "MVS" encoding (1011): the adaptive-quality picture macOS Screen
//! Sharing sends. 8×8 tiles: flat colours, two-colour bitmaps, copies of a
//! neighbour, a cache of earlier tiles, and DCT tiles (JPEG-like, with Rice
//! coded luma and Huffman coded chroma). A full update codes every tile; a
//! partial update codes changes against the last full update.
//!
//! Pixels are written as B, G, R, 255 into the caller's framebuffer.

const CACHE_SIZE: usize = 65000;
const CACHE_Y: usize = 64;
const CACHE_CR: usize = 15;
const CACHE_CB: usize = 20;
const CACHE_ENTRY: usize = CACHE_Y + CACHE_CR + CACHE_CB;

/// Coefficient buffer layout: Y, Cb, Cr (64 each, zigzag order).
const CB: usize = 64;
const CR: usize = 128;

/// Zigzag position → natural (row * 8 + col) index.
const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50,
    43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

const DEFAULT_LUMA: [u8; 64] = [
    16, 11, 11, 14, 24, 22, 24, 33, 11, 12, 11, 11, 26, 18, 19, 23, 13, 13, 14, 24, 20, 21, 22, 28, 13, 17, 14, 21, 23, 25, 34, 34, 17, 22, 18, 25,
    31, 32, 34, 44, 24, 20, 17, 27, 35, 40, 44, 54, 30, 35, 28, 30, 34, 44, 54, 64, 35, 30, 33, 38, 45, 55, 65, 75,
];
const DEFAULT_CHROMA: [u8; 64] = [
    19, 19, 24, 47, 76, 99, 99, 99, 19, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99, 99, 47, 66, 99, 99, 99, 99, 99, 99, 76, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
];

// JPEG K.5 AC luminance Huffman table.
const AC_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 125];
const AC_VALUES: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xA1, 0x08,
    0x23, 0x42, 0xB1, 0xC1, 0x15, 0x52, 0xD1, 0xF0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0A, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x25, 0x26, 0x27, 0x28,
    0x29, 0x2A, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59,
    0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
    0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6,
    0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE1, 0xE2,
    0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA,
];

type R<T> = Result<T, String>;

fn int8(v: i32) -> i32 {
    ((v + 128) & 0xFF) - 128
}
fn clamp255(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

// ------------------------------------------------------------------ bits

/// MSB-first bit reader.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize, // in bits
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Bits { data, pos: 0 }
    }
    #[inline]
    fn bit(&mut self) -> R<u32> {
        let byte = *self.data.get(self.pos >> 3).ok_or("read past the end")?;
        let b = (byte >> (7 - (self.pos & 7))) & 1;
        self.pos += 1;
        Ok(b as u32)
    }
    #[inline]
    fn bits(&mut self, n: u32) -> R<u32> {
        let mut v = 0;
        for _ in 0..n {
            v = (v << 1) | self.bit()?;
        }
        Ok(v)
    }
    fn ones(&mut self) -> R<u32> {
        let mut n = 0;
        while self.bit()? == 1 {
            n += 1;
        }
        Ok(n)
    }
}

// ------------------------------------------------------------------ entropy coding

fn signed(mag: i32, sign: u32) -> i32 {
    if sign == 1 { -mag } else { mag }
}

fn dc_rice(b: &mut Bits) -> R<i32> {
    let n = b.ones()? as i32;
    Ok(match n {
        0 => {
            if b.bit()? == 0 {
                return Ok(0);
            }
            signed(1, b.bit()?)
        }
        1 => {
            let m = 2 + b.bits(1)? as i32;
            signed(m, b.bit()?)
        }
        2 => {
            let m = 4 + b.bits(2)? as i32;
            signed(m, b.bit()?)
        }
        _ => {
            let m = ((n << 3) | b.bits(3)? as i32) - 16;
            signed(m, b.bit()?)
        }
    })
}

fn ac_rice_standard(b: &mut Bits) -> R<i32> {
    let n = b.ones()? as i32;
    let m = match n {
        0 => 2 + b.bits(1)? as i32,
        1 => 4 + b.bits(2)? as i32,
        _ => ((n << 3) | b.bits(3)? as i32) - 8,
    };
    Ok(signed(m, b.bit()?))
}

fn ac_rice_near_dc(b: &mut Bits) -> R<i32> {
    let n = b.ones()? as i32;
    let m = if n <= 3 { 2 + n * 4 + b.bits(2)? as i32 } else { 18 + (n - 4) * 8 + b.bits(3)? as i32 };
    Ok(signed(m, b.bit()?))
}

fn quant_step(pos: usize, threshold: usize) -> i32 {
    if pos <= 5 {
        if threshold > 14 {
            return 2;
        }
        return if pos < threshold { 8 } else { 16 };
    }
    if threshold > 14 && pos < threshold {
        return 2;
    }
    if threshold > 14 {
        return 8;
    }
    if pos < threshold { 8 } else { 16 }
}

enum Ac {
    Value(i32),
    Eob,
    Skip(usize),
}

fn ac_coefficient(b: &mut Bits, pos: usize, threshold: usize) -> R<Ac> {
    if b.bit()? == 1 {
        let raw = if pos <= 5 { ac_rice_near_dc(b)? } else { ac_rice_standard(b)? };
        return Ok(Ac::Value(raw * quant_step(pos, threshold)));
    }
    Ok(match b.bits(2)? {
        0 => Ac::Value(0),
        1 => {
            if b.bit()? == 0 {
                Ac::Eob
            } else {
                let ext = b.bits(2)? as usize;
                if ext < 3 {
                    Ac::Skip(ext + 3)
                } else {
                    let mut run = 6;
                    loop {
                        let chunk = b.bits(3)? as usize;
                        run += chunk;
                        if chunk < 7 || run + pos >= 64 {
                            break;
                        }
                    }
                    Ac::Skip(run)
                }
            }
        }
        2 => Ac::Value(quant_step(pos, threshold)),
        _ => Ac::Value(-quant_step(pos, threshold)),
    })
}

struct Huffman {
    max_code: [i32; 17],
    min_code: [i32; 17],
    val_ptr: [i32; 17],
}

impl Huffman {
    fn new() -> Self {
        let mut h = Huffman { max_code: [-1; 17], min_code: [0; 17], val_ptr: [0; 17] };
        let (mut code, mut idx) = (0i32, 0i32);
        for len in 1..=16 {
            let count = AC_BITS[len - 1] as i32;
            if count == 0 {
                code <<= 1;
                continue;
            }
            h.min_code[len] = code;
            h.val_ptr[len] = idx;
            idx += count;
            h.max_code[len] = code + count - 1;
            code = (code + count) << 1;
        }
        h
    }
    fn symbol(&self, b: &mut Bits) -> R<u8> {
        let mut code = 0i32;
        for len in 1..=16 {
            code = (code << 1) | b.bit()? as i32;
            if self.max_code[len] >= 0 && code <= self.max_code[len] {
                return Ok(AC_VALUES[(self.val_ptr[len] + code - self.min_code[len]) as usize]);
            }
        }
        Err("bad Huffman code".into())
    }
    /// AC coefficients of one chroma plane at `offset`, positions 1..=limit.
    fn decode_ac(&self, b: &mut Bits, coeffs: &mut [i32; 192], offset: usize, limit: usize) -> R<()> {
        let mut k = 0;
        while k < limit {
            let s = self.symbol(b)?;
            let (run, size) = ((s >> 4) as usize, (s & 15) as u32);
            if size == 0 {
                if run != 15 {
                    break;
                }
                k += 16;
                continue;
            }
            k += run;
            let raw = b.bits(size)? as i32;
            let v = if raw < (1 << (size - 1)) { raw - (1 << size) + 1 } else { raw };
            coeffs[offset + (k + 1).min(63)] = v;
            k += 1;
        }
        Ok(())
    }
}

// ------------------------------------------------------------------ IDCT (libjpeg islow)

fn range_limit(v: i64) -> u8 {
    let v = (v & 0x3FF) as i32;
    if v < 128 {
        (v + 128) as u8
    } else if v < 512 {
        255
    } else if v < 896 {
        0
    } else {
        (v - 896) as u8
    }
}

const PASS1: i64 = 2;
const CONST: i64 = 13;

fn idct_flat(dc: i64) -> u8 {
    range_limit(((dc << PASS1) + (1 << (PASS1 + 2))) >> (PASS1 + 3))
}

fn idct8x8(block: &[i64; 64], out: &mut [u8; 64]) {
    const F0298: i64 = 2446;
    const F0390: i64 = 3196;
    const F0541: i64 = 4433;
    const F0765: i64 = 6270;
    const F0899: i64 = 7373;
    const F1175: i64 = 9633;
    const F1501: i64 = 12299;
    const F1847: i64 = 15137;
    const F1961: i64 = 16069;
    const F2053: i64 = 16819;
    const F2562: i64 = 20995;
    const F3072: i64 = 25172;
    let mut ws = [0i64; 64];
    // One 1-D pass over 8 values at stride `st` from `get`, giving 8 outputs (even part first).
    #[inline(always)]
    fn pass(v: [i64; 8]) -> [i64; 8] {
        let (z2, z3) = (v[2], v[6]);
        let z1 = (z2 + z3) * F0541;
        let tmp2 = z1 - z3 * F1847;
        let tmp3 = z1 + z2 * F0765;
        let tmp0 = (v[0] + v[4]) << CONST;
        let tmp1 = (v[0] - v[4]) << CONST;
        let (t10, t13, t11, t12) = (tmp0 + tmp3, tmp0 - tmp3, tmp1 + tmp2, tmp1 - tmp2);
        let (mut a0, mut a1, mut a2, mut a3) = (v[7], v[5], v[3], v[1]);
        let mut z1 = a0 + a3;
        let mut z2 = a1 + a2;
        let mut z3 = a0 + a2;
        let mut z4 = a1 + a3;
        let z5 = (z3 + z4) * F1175;
        a0 *= F0298;
        a1 *= F2053;
        a2 *= F3072;
        a3 *= F1501;
        z1 *= -F0899;
        z2 *= -F2562;
        z3 = z3 * -F1961 + z5;
        z4 = z4 * -F0390 + z5;
        a0 += z1 + z3;
        a1 += z2 + z4;
        a2 += z2 + z3;
        a3 += z1 + z4;
        [t10 + a3, t11 + a2, t12 + a1, t13 + a0, t13 - a0, t12 - a1, t11 - a2, t10 - a3]
    }
    for c in 0..8 {
        if (1..8).all(|r| block[c + r * 8] == 0) {
            let dc = block[c] << PASS1;
            for r in 0..8 {
                ws[c + r * 8] = dc;
            }
            continue;
        }
        let o = pass(std::array::from_fn(|r| block[c + r * 8]));
        let shift = CONST - PASS1;
        for r in 0..8 {
            ws[c + r * 8] = (o[r] + (1 << (shift - 1))) >> shift;
        }
    }
    for r in 0..8 {
        let o = pass(std::array::from_fn(|c| ws[r * 8 + c]));
        let shift = CONST + PASS1 + 3;
        for c in 0..8 {
            out[r * 8 + c] = range_limit((o[c] + (1 << (shift - 1))) >> shift);
        }
    }
}

// ------------------------------------------------------------------ colour

struct Ycc {
    cr_r: [i32; 256],
    cb_b: [i32; 256],
    cr_g: [i32; 256],
    cb_g: [i32; 256],
}

impl Ycc {
    fn new() -> Self {
        let mut t = Ycc { cr_r: [0; 256], cb_b: [0; 256], cr_g: [0; 256], cb_g: [0; 256] };
        for i in 0..256 {
            let x = i as i32 - 128;
            t.cr_r[i] = (91881 * x + 32768) >> 16;
            t.cb_b[i] = (116130 * x + 32768) >> 16;
            t.cr_g[i] = -46802 * x;
            t.cb_g[i] = -22554 * x + 32768;
        }
        t
    }
    /// B, G, R, 255.
    #[inline]
    fn bgrx(&self, y: u8, cb: u8, cr: u8) -> [u8; 4] {
        let y = y as i32;
        let (cb, cr) = (cb as usize, cr as usize);
        [
            clamp255(y + self.cb_b[cb]),
            clamp255(y + ((self.cb_g[cb] + self.cr_g[cr]) >> 16)),
            clamp255(y + self.cr_r[cr]),
            255,
        ]
    }
}

// ------------------------------------------------------------------ decoder

/// A changed area of the framebuffer, to show.
pub type Dirty = Option<(usize, usize, usize, usize)>;

pub struct Decoder {
    luma: [u8; 64],
    chroma: [u8; 64],
    ycc: Ycc,
    huff: Huffman,
    coeffs: [i32; 192],
    dpcm: [i32; 192],
    tile: [[u8; 4]; 64],
    solid: [u8; 4],
    two_a: [u8; 4],
    two_b: [u8; 4],
    cache: Vec<i8>,
    cache_write: usize,
    cache_last: usize,
    cache_count: usize,
    // Per screen tile (8×8 grid of the whole framebuffer), set by full updates.
    fb_w: usize,
    fb_h: usize,
    tiles_x: usize,
    desc_threshold: Vec<u8>,
    desc_y: Vec<i8>,
    desc_cb_valid: Vec<bool>,
    desc_cb_dc: Vec<i8>,
    desc_cr_valid: Vec<bool>,
    desc_cr_dc: Vec<i8>,
    desc_seq: Vec<u32>,
    desc_ref: Vec<i32>,
    desc_match: Vec<(i32, i32)>,
    frame_seq: u32,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder {
    pub fn new() -> Self {
        Decoder {
            luma: DEFAULT_LUMA,
            chroma: DEFAULT_CHROMA,
            ycc: Ycc::new(),
            huff: Huffman::new(),
            coeffs: [0; 192],
            dpcm: [0; 192],
            tile: [[0; 4]; 64],
            solid: [0; 4],
            two_a: [0; 4],
            two_b: [0; 4],
            cache: Vec::new(),
            cache_write: 0,
            cache_last: 0,
            cache_count: 0,
            fb_w: 0,
            fb_h: 0,
            tiles_x: 0,
            desc_threshold: vec![],
            desc_y: vec![],
            desc_cb_valid: vec![],
            desc_cb_dc: vec![],
            desc_cr_valid: vec![],
            desc_cr_dc: vec![],
            desc_seq: vec![],
            desc_ref: vec![],
            desc_match: vec![],
            frame_seq: 0,
        }
    }

    fn ensure(&mut self, w: usize, h: usize) {
        if w == self.fb_w && h == self.fb_h {
            return;
        }
        self.fb_w = w;
        self.fb_h = h;
        self.tiles_x = w.div_ceil(8);
        let n = self.tiles_x * h.div_ceil(8);
        self.desc_threshold = vec![0; n];
        self.desc_y = vec![0; n * 64];
        self.desc_cb_valid = vec![false; n];
        self.desc_cb_dc = vec![0; n];
        self.desc_cr_valid = vec![false; n];
        self.desc_cr_dc = vec![0; n];
        self.desc_seq = vec![0; n];
        self.desc_ref = vec![-1; n];
        self.desc_match = vec![(0, 0); n];
    }

    /// Decodes one rectangle's payload (after its length) into `fb` (BGRX,
    /// `fb_w`×`fb_h`). Returns the area that changed.
    pub fn decode(&mut self, data: &[u8], x: usize, y: usize, w: usize, h: usize, fb: &mut [u8], fb_w: usize, fb_h: usize) -> R<Dirty> {
        self.ensure(fb_w, fb_h);
        let Some(&kind) = data.first() else { return Ok(None) };
        if kind != 2 && (x + w > fb_w || y + h > fb_h) {
            return Err(format!("rectangle {w}x{h}+{x}+{y} outside the screen"));
        }
        match kind {
            2 => {
                if data.len() == 129 {
                    self.luma.copy_from_slice(&data[1..65]);
                    self.chroma.copy_from_slice(&data[65..129]);
                }
                Ok(None)
            }
            0 => {
                let r = self.full(data, x, y, w, h, fb);
                // Show what was decoded even when the end went wrong.
                r.map(|_| Some((x, y, w, h)))
            }
            1 => self.partial(data, x, y, w, h, fb),
            k => Err(format!("unknown MVS update type {k}")),
        }
    }

    fn put_tile(&self, fb: &mut [u8], tx: usize, ty: usize, tw: usize, th: usize) {
        for r in 0..th {
            let o = ((ty + r) * self.fb_w + tx) * 4;
            for c in 0..tw {
                fb[o + c * 4..o + c * 4 + 4].copy_from_slice(&self.tile[r * 8 + c]);
            }
        }
    }

    fn copy_tile(&self, fb: &mut [u8], sx: i32, sy: i32, dx: usize, dy: usize, tw: usize, th: usize) {
        if sx < 0 || sy < 0 {
            return;
        }
        let (sx, sy) = (sx as usize, sy as usize);
        let n = tw.min(self.fb_w.saturating_sub(sx)) * 4;
        for r in 0..th {
            if sy + r >= self.fb_h {
                break;
            }
            let s = ((sy + r) * self.fb_w + sx) * 4;
            let d = ((dy + r) * self.fb_w + dx) * 4;
            fb.copy_within(s..s + n, d);
        }
    }

    fn full(&mut self, data: &[u8], x: usize, y: usize, w: usize, h: usize, fb: &mut [u8]) -> R<()> {
        if data.len() < 6 {
            return Err("short full update".into());
        }
        let (t1, t2) = (data[1] as usize, data[2] as usize);
        let tiles_x = w.div_ceil(8);
        let total = tiles_x * h.div_ceil(8);
        let body_at = ((data[3] as usize) << 16) | ((data[4] as usize) << 8) | data[5] as usize;
        if body_at < 6 || body_at > data.len() {
            return Err(format!("bad body offset {body_at}"));
        }
        let mut hb = Bits::new(&data[6..body_at]);
        let mut bb = Bits::new(&data[body_at..]);
        hb.bit()?; // ignored by Apple's viewer

        self.frame_seq += 1;
        self.dpcm = [0; 192];
        self.solid = [0, 0, 0, 255];
        self.two_a = [255, 255, 255, 255];
        self.two_b = self.ycc_rgb_to_bgrx([181, 213, 254]);

        let mut prev_dct: Option<usize> = None;
        let (mut prev_x, mut prev_y) = (x as i32, y as i32);
        let mut i = 0;
        while i < total {
            let kind = hb.bits(3)?;
            let mut count = 1usize;
            if hb.bit()? == 1 {
                let v4 = hb.bits(4)? as usize;
                count = if v4 < 15 {
                    v4 + 2
                } else {
                    let b1 = hb.bits(8)? as usize;
                    let v = if b1 & 0x80 == 0 {
                        b1
                    } else {
                        let b2 = hb.bits(8)? as usize;
                        if b2 & 0x80 == 0 {
                            (b2 << 7) | (b1 & 0x7F)
                        } else {
                            let b3 = hb.bits(8)? as usize;
                            (b3 << 14) | ((b2 & 0x7F) << 7) | (b1 & 0x7F)
                        }
                    };
                    v + 17
                };
            }
            while count > 0 && i < total {
                let (col, row) = (i % tiles_x, i / tiles_x);
                let (tx, ty) = (x + col * 8, y + row * 8);
                let (tw, th) = (8.min(x + w - tx), 8.min(y + h - ty));
                let si = (ty >> 3) * self.tiles_x + (tx >> 3);
                self.desc_seq[si] = self.frame_seq;
                self.desc_ref[si] = -1;
                let mut render = true;
                match kind {
                    0 => self.tile = [[255; 4]; 64],
                    1 => {
                        self.desc_ref[si] = si as i32 - 1;
                        self.desc_match[si] = (prev_x, prev_y);
                        self.copy_tile(fb, prev_x, prev_y, tx, ty, tw, th);
                        render = false;
                    }
                    2 => {
                        self.desc_ref[si] = si as i32 - self.tiles_x as i32;
                        self.desc_match[si] = (tx as i32, ty as i32 - 8);
                        self.copy_tile(fb, tx as i32, ty as i32 - 8, tx, ty, tw, th);
                        render = false;
                    }
                    3 => self.bw_bitmap(&mut bb)?,
                    4 => self.solid_or_two(&mut bb)?,
                    5 => {
                        self.dct(&mut bb, t1, t2, si, prev_dct)?;
                        prev_dct = Some(si);
                    }
                    6 => {
                        let idx = bb.bits(16)? as usize;
                        render = self.load_cache(idx);
                    }
                    _ => render = self.load_cache((self.cache_last + 1) & 0xFFFF),
                }
                if render {
                    self.put_tile(fb, tx, ty, tw, th);
                }
                prev_x = tx as i32;
                prev_y = ty as i32;
                count -= 1;
                i += 1;
            }
        }
        // Both bit streams end with 'm'; anything else means they were read wrong.
        let (he, be) = (hb.bits(8)?, bb.bits(8)?);
        if he != 0x6d || be != 0x6d {
            return Err(format!("end markers {he:#x} {be:#x}, not 0x6d"));
        }
        Ok(())
    }

    fn partial(&mut self, data: &[u8], x: usize, y: usize, w: usize, h: usize, fb: &mut [u8]) -> R<Dirty> {
        if data.len() < 3 {
            return Err("short partial update".into());
        }
        let cr_limit = (data[1] as usize).min(64);
        let cb_limit = (data[2] as usize).min(64);
        let tiles_x = w.div_ceil(8);
        let total = tiles_x * h.div_ceil(8);
        let mut b = Bits::new(&data[3..]);
        let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
        let mut result = Ok(());
        for i in 0..total {
            let (col, row) = (i % tiles_x, i / tiles_x);
            let (tx, ty) = (x + col * 8, y + row * 8);
            let (tw, th) = (8.min(x + w - tx), 8.min(y + h - ty));
            let si = (ty >> 3) * self.tiles_x + (tx >> 3);
            let changed = match b.bits(2) {
                Err(e) => {
                    result = Err(e);
                    break;
                }
                Ok(0) => false,
                Ok(1) => match self.partial_dct(&mut b, si, cr_limit, cb_limit) {
                    Ok(()) => {
                        self.put_tile(fb, tx, ty, tw, th);
                        true
                    }
                    Err(e) => {
                        result = Err(e);
                        break;
                    }
                },
                Ok(2) => {
                    let r = self.desc_ref[si];
                    if r >= 0 && (r as usize) < self.desc_seq.len() && self.desc_seq[si] == self.desc_seq[r as usize] {
                        let (mx, my) = self.desc_match[si];
                        self.copy_tile(fb, mx, my, tx, ty, tw, th);
                        true
                    } else {
                        false
                    }
                }
                Ok(_) => {
                    let idx = match b.bit() {
                        Ok(1) => (self.cache_last + 1) & 0xFFFF,
                        Ok(_) => match b.bits(16) {
                            Ok(v) => v as usize,
                            Err(e) => {
                                result = Err(e);
                                break;
                            }
                        },
                        Err(e) => {
                            result = Err(e);
                            break;
                        }
                    };
                    if self.load_cache(idx) {
                        self.put_tile(fb, tx, ty, tw, th);
                        true
                    } else {
                        false
                    }
                }
            };
            if changed {
                x0 = x0.min(tx);
                y0 = y0.min(ty);
                x1 = x1.max(tx + tw);
                y1 = y1.max(ty + th);
            }
        }
        let dirty = (x1 > x0).then(|| (x0, y0, x1 - x0, y1 - y0));
        match result {
            Ok(()) => Ok(dirty),
            Err(e) if dirty.is_some() => {
                eprintln!("rz-vnc: MVS partial update: {e}");
                Ok(dirty)
            }
            Err(e) => Err(e),
        }
    }

    fn partial_dct(&mut self, b: &mut Bits, si: usize, cr_limit: usize, cb_limit: usize) -> R<()> {
        if !self.desc_cr_valid[si] || !self.desc_cb_valid[si] {
            return Err("partial DCT tile without a full update to start from".into());
        }
        self.coeffs = [0; 192];
        let mut entry = [0i8; CACHE_ENTRY];
        let threshold = self.desc_threshold[si] as usize;
        let base = si * 64;
        let end_desc = base + 64;
        let y0 = self.desc_y[base] as i32;
        self.coeffs[0] = y0;
        entry[0] = y0 as i8;
        let ac_count = b.bits(6)? as usize;
        let end = ac_count + 1;
        let mut dp = base + 1;
        let mut ep = 1;
        let prev_at = |dp: usize, desc: &[i8]| if dp < end_desc { desc[dp] as i32 } else { 0 };
        let phase1_end = end.min(threshold);
        if threshold < 15 {
            for pos in 1..phase1_end {
                let prev = prev_at(dp, &self.desc_y);
                dp += 1;
                let v = if prev == 0 {
                    int8(dc_rice(b)?)
                } else {
                    let d = b.bits(3)? as i32;
                    int8(if prev >= 0 { prev + d } else { prev - d })
                };
                self.coeffs[pos] = v;
                entry[ep] = v as i8;
                ep += 1;
            }
        } else {
            for pos in 1..phase1_end {
                let prev = prev_at(dp, &self.desc_y);
                dp += 1;
                let v = if prev == 0 {
                    if b.bit()? == 1 {
                        if b.bit()? == 1 { -1 } else { 1 }
                    } else {
                        0
                    }
                } else {
                    let d = b.bit()? as i32;
                    int8(if prev >= 0 { prev + d } else { prev - d })
                };
                self.coeffs[pos] = v;
                entry[ep] = v as i8;
                ep += 1;
            }
        }
        if ac_count >= threshold {
            let bits = if threshold < 15 { 4 } else { 3 };
            for pos in threshold..end {
                let prev = prev_at(dp, &self.desc_y);
                dp += 1;
                let v = if prev == 0 {
                    int8(dc_rice(b)?)
                } else {
                    let d = b.bits(bits)? as i32;
                    int8(if prev >= 0 { prev + d } else { prev - d })
                };
                if pos < 64 {
                    self.coeffs[pos] = v;
                }
                if ep < CACHE_Y {
                    entry[ep] = v as i8;
                }
                ep += 1;
            }
        }
        self.coeffs[CR] = chroma_dc_delta(b, self.desc_cr_dc[si] as i32)?;
        self.huff.decode_ac(b, &mut self.coeffs, CR, cr_limit)?;
        for i in 0..CACHE_CR {
            entry[CACHE_Y + i] = self.coeffs[CR + i] as i8;
        }
        self.coeffs[CB] = chroma_dc_delta(b, self.desc_cb_dc[si] as i32)?;
        self.huff.decode_ac(b, &mut self.coeffs, CB, cb_limit)?;
        for i in 0..CACHE_CB {
            entry[CACHE_Y + CACHE_CR + i] = self.coeffs[CB + i] as i8;
        }
        self.render();
        // Only partial DCT tiles enter the cache.
        if self.cache.is_empty() {
            self.cache = vec![0; (CACHE_SIZE + 1) * CACHE_ENTRY];
        }
        self.cache_write += 1;
        if self.cache_write == CACHE_SIZE {
            self.cache_write = 1;
        }
        self.cache_count += 1;
        let at = self.cache_write * CACHE_ENTRY;
        self.cache[at..at + CACHE_ENTRY].copy_from_slice(&entry);
        Ok(())
    }

    fn load_cache(&mut self, idx: usize) -> bool {
        if idx == 0 || idx > CACHE_SIZE || idx > self.cache_count || self.cache.is_empty() {
            return false;
        }
        self.coeffs = [0; 192];
        let at = idx * CACHE_ENTRY;
        for i in 0..CACHE_Y {
            self.coeffs[i] = self.cache[at + i] as i32;
        }
        for i in 0..CACHE_CR {
            self.coeffs[CR + i] = self.cache[at + CACHE_Y + i] as i32;
        }
        for i in 0..CACHE_CB {
            self.coeffs[CB + i] = self.cache[at + CACHE_Y + CACHE_CR + i] as i32;
        }
        self.render();
        self.cache_last = idx;
        true
    }

    fn bw_bitmap(&mut self, b: &mut Bits) -> R<()> {
        let rows = b.bits(8)?;
        for r in 0..8 {
            let px = if (rows >> (7 - r)) & 1 == 1 { 0xFF } else { b.bits(8)? };
            for c in 0..8 {
                let v = if (px >> (7 - c)) & 1 == 1 { 255 } else { 0 };
                self.tile[r * 8 + c] = [v, v, v, 255];
            }
        }
        Ok(())
    }

    fn solid_or_two(&mut self, b: &mut Bits) -> R<()> {
        let two = b.bit()? == 1;
        let reuse = b.bit()? == 1;
        if !two {
            if !reuse {
                self.solid = self.ycc20(b)?;
            }
            self.tile = [self.solid; 64];
        } else {
            if !reuse {
                self.two_a = self.ycc20(b)?;
                self.two_b = self.ycc20(b)?;
            }
            let rows = b.bits(8)?;
            for r in 0..8 {
                let px = if (rows >> (7 - r)) & 1 == 1 { 0xFF } else { b.bits(8)? };
                for c in 0..8 {
                    self.tile[r * 8 + c] = if (px >> (7 - c)) & 1 == 1 { self.two_a } else { self.two_b };
                }
            }
        }
        Ok(())
    }

    fn ycc20(&self, b: &mut Bits) -> R<[u8; 4]> {
        let y = b.bits(8)? as u8;
        let cb = (b.bits(6)? << 2) as u8;
        let cr = (b.bits(6)? << 2) as u8;
        Ok(self.ycc.bgrx(y, cb, cr))
    }

    fn ycc_rgb_to_bgrx(&self, rgb: [u8; 3]) -> [u8; 4] {
        [rgb[2], rgb[1], rgb[0], 255]
    }

    fn dct(&mut self, b: &mut Bits, t1: usize, t2: usize, si: usize, prev: Option<usize>) -> R<()> {
        self.coeffs = [0; 192];
        if b.bit()? == 1 {
            // Repeat of the previous DCT tile, descriptor included.
            if let Some(p) = prev {
                self.coeffs[..64].copy_from_slice(&self.dpcm[..64]);
                self.coeffs[CB] = self.dpcm[CB];
                self.coeffs[CR] = self.dpcm[CR];
                self.copy_desc(p, si);
            }
        } else {
            let dc_mode = b.bit()?;
            let threshold = if b.bit()? == 1 { t2 } else { t1 };
            if dc_mode == 0 {
                let r = dc_rice(b)?;
                let half = (self.dpcm[CB] + (self.dpcm[CB] < 0) as i32) >> 1;
                self.coeffs[CB] = (half - r) * 2;
                let r = dc_rice(b)?;
                let half = (self.dpcm[CR] + (self.dpcm[CR] < 0) as i32) >> 1;
                self.coeffs[CR] = (half - r) * 2;
            } else {
                self.coeffs[CB] = self.dpcm[CB];
                self.coeffs[CR] = self.dpcm[CR];
            }
            self.coeffs[0] = self.dpcm[0] - dc_rice(b)?;
            let mut pos = 1;
            while pos < 64 {
                match ac_coefficient(b, pos, threshold)? {
                    Ac::Eob => break,
                    Ac::Skip(n) => pos += n,
                    Ac::Value(v) => {
                        self.coeffs[pos] = v;
                        pos += 1;
                    }
                }
            }
            self.desc_threshold[si] = threshold as u8;
            for i in 0..64 {
                self.desc_y[si * 64 + i] = self.coeffs[i] as i8;
            }
            self.desc_cb_valid[si] = true;
            self.desc_cb_dc[si] = self.coeffs[CB] as i8;
            self.desc_cr_valid[si] = true;
            self.desc_cr_dc[si] = self.coeffs[CR] as i8;
        }
        self.dpcm = self.coeffs;
        self.render();
        Ok(())
    }

    fn copy_desc(&mut self, from: usize, to: usize) {
        self.desc_threshold[to] = self.desc_threshold[from];
        self.desc_y.copy_within(from * 64..from * 64 + 64, to * 64);
        self.desc_cb_valid[to] = self.desc_cb_valid[from];
        self.desc_cb_dc[to] = self.desc_cb_dc[from];
        self.desc_cr_valid[to] = self.desc_cr_valid[from];
        self.desc_cr_dc[to] = self.desc_cr_dc[from];
        self.desc_seq[to] = self.desc_seq[from];
        self.desc_ref[to] = self.desc_ref[from];
        self.desc_match[to] = self.desc_match[from];
    }

    /// Dequantises and transforms one plane: a flat value, or the 64 samples in `out`.
    fn plane(&self, at: usize, quant: &[u8; 64], out: &mut [u8; 64]) -> Option<u8> {
        let mut dq = [0i64; 64];
        let mut ac = 0;
        for i in 1..64 {
            let n = ZIGZAG[i];
            let v = self.coeffs[at + i];
            ac |= v;
            dq[n] = v as i64 * quant[n] as i64;
        }
        let dc = self.coeffs[at] as i64 * quant[0] as i64;
        if ac == 0 {
            return Some(idct_flat(dc));
        }
        dq[0] = dc;
        idct8x8(&dq, out);
        None
    }

    fn render(&mut self) {
        let (mut ys, mut cbs, mut crs) = ([0u8; 64], [0u8; 64], [0u8; 64]);
        if let Some(v) = self.plane(0, &self.luma, &mut ys) {
            ys = [v; 64];
        }
        if let Some(v) = self.plane(CB, &self.chroma, &mut cbs) {
            cbs = [v; 64];
        }
        if let Some(v) = self.plane(CR, &self.chroma, &mut crs) {
            crs = [v; 64];
        }
        for i in 0..64 {
            self.tile[i] = self.ycc.bgrx(ys[i], cbs[i], crs[i]);
        }
    }
}

fn chroma_dc_delta(b: &mut Bits, base: i32) -> R<i32> {
    let bit = b.bit()? as i32;
    if base != 0 {
        return Ok(int8(if base >= 0 { base + bit } else { base - bit }));
    }
    if bit == 1 {
        return Ok(if b.bit()? == 1 { -1 } else { 1 });
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A full screen from macOS 15's Screen Sharing (a landscape video frame), as
    /// it came: the quantisation rectangle, then the full update. Each is a u32
    /// length and its data.
    #[test]
    fn decodes_a_real_full_update() {
        let d = include_bytes!("../tests/data/mvs-1920x1200.bin");
        let n = u32::from_be_bytes(d[0..4].try_into().unwrap()) as usize;
        let quant = &d[4..4 + n];
        let rest = &d[4 + n..];
        let m = u32::from_be_bytes(rest[0..4].try_into().unwrap()) as usize;
        let full = &rest[4..4 + m];
        let (w, h) = (1920, 1200);
        let mut fb = vec![0u8; w * h * 4];
        let mut dec = Decoder::new();
        assert_eq!(dec.decode(quant, 0, 0, 0, 0, &mut fb, w, h).unwrap(), None);
        assert_eq!(dec.decode(full, 0, 0, w, h, &mut fb, w, h).unwrap(), Some((0, 0, w, h)));
        // A forest: mostly dark greens and browns, nothing left black.
        let black = fb.chunks_exact(4).filter(|p| p[0] == 0 && p[1] == 0 && p[2] == 0).count();
        assert!(black < w * h / 100, "{black} black pixels");
        let (mut r, mut g, mut b) = (0u64, 0u64, 0u64);
        for p in fb.chunks_exact(4) {
            b += p[0] as u64;
            g += p[1] as u64;
            r += p[2] as u64;
        }
        assert!(g > b && r > b, "average colour r{r} g{g} b{b}");
    }

    #[test]
    fn flat_idct_matches_full_idct() {
        for dc in [-1024i64, -300, -1, 0, 1, 77, 500, 1016] {
            let mut block = [0i64; 64];
            block[0] = dc;
            let mut out = [0u8; 64];
            // The full transform of a DC-only block (forced past the shortcut).
            block[8] = 0;
            idct8x8(&block, &mut out);
            assert!(out.iter().all(|&v| v == idct_flat(dc)), "dc {dc}: {} vs {}", out[0], idct_flat(dc));
        }
    }

    #[test]
    fn rice_codes() {
        // "0 0" → 0; "0 1 1" → -1; "10 1 0" → 3 (2 + 1, positive)
        let data = [0b0001_1101, 0b0000_0000];
        let mut b = Bits::new(&data);
        assert_eq!(dc_rice(&mut b).unwrap(), 0);
        assert_eq!(dc_rice(&mut b).unwrap(), -1);
        assert_eq!(dc_rice(&mut b).unwrap(), 3);
    }
}
