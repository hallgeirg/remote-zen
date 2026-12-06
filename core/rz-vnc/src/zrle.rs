//! ZRLE decoding (RFC 6143 §7.7.6) for 32bpp depth-24 pixels, where a
//! compressed pixel (CPIXEL) is the 3 low bytes: B, G, R.

use flate2::{Decompress, FlushDecompress, Status};

pub struct Decoder {
    z: Decompress,
    out: Vec<u8>,
}

struct Cursor<'a> {
    d: &'a [u8],
    p: usize,
}

impl<'a> Cursor<'a> {
    fn u8(&mut self) -> Result<u8, String> {
        let b = *self.d.get(self.p).ok_or("ZRLE data ended early")?;
        self.p += 1;
        Ok(b)
    }
    fn cpixel(&mut self) -> Result<[u8; 4], String> {
        let s = self.d.get(self.p..self.p + 3).ok_or("ZRLE data ended early")?;
        self.p += 3;
        Ok([s[0], s[1], s[2], 0xff])
    }
    fn run(&mut self) -> Result<usize, String> {
        let mut n = 1;
        loop {
            let b = self.u8()?;
            n += b as usize;
            if b != 255 {
                return Ok(n);
            }
        }
    }
}

impl Decoder {
    pub fn new() -> Self {
        // One zlib stream for the whole connection.
        Decoder { z: Decompress::new(true), out: Vec::new() }
    }

    /// Decodes one rectangle's data (after the u32 length) into `dst` as BGRA rows.
    pub fn decode(&mut self, data: &[u8], w: usize, h: usize, dst: &mut Vec<u8>) -> Result<(), String> {
        self.out.clear();
        let mut input = data;
        let mut chunk = vec![0u8; 64 * 1024];
        while !input.is_empty() {
            let (bi, bo) = (self.z.total_in(), self.z.total_out());
            let st = self.z.decompress(input, &mut chunk, FlushDecompress::Sync).map_err(|e| format!("zlib: {e}"))?;
            let used = (self.z.total_in() - bi) as usize;
            let made = (self.z.total_out() - bo) as usize;
            self.out.extend_from_slice(&chunk[..made]);
            input = &input[used..];
            if used == 0 && made == 0 || st == Status::StreamEnd {
                break;
            }
        }
        // Output may exceed one chunk with input fully consumed: drain.
        loop {
            let bo = self.z.total_out();
            self.z.decompress(&[], &mut chunk, FlushDecompress::Sync).map_err(|e| format!("zlib: {e}"))?;
            let made = (self.z.total_out() - bo) as usize;
            if made == 0 {
                break;
            }
            self.out.extend_from_slice(&chunk[..made]);
        }

        dst.clear();
        dst.resize(w * h * 4, 0);
        let mut c = Cursor { d: &self.out, p: 0 };
        for ty in (0..h).step_by(64) {
            for tx in (0..w).step_by(64) {
                let tw = 64.min(w - tx);
                let th = 64.min(h - ty);
                tile(&mut c, dst, w, tx, ty, tw, th)?;
            }
        }
        Ok(())
    }
}

fn tile(c: &mut Cursor, dst: &mut [u8], stride_px: usize, tx: usize, ty: usize, tw: usize, th: usize) -> Result<(), String> {
    let set = |i: usize, px: [u8; 4], dst: &mut [u8]| {
        let (x, y) = (tx + i % tw, ty + i / tw);
        let o = (y * stride_px + x) * 4;
        dst[o..o + 4].copy_from_slice(&px);
    };
    let n = tw * th;
    let sub = c.u8()?;
    match sub {
        0 => {
            for i in 0..n {
                let p = c.cpixel()?;
                set(i, p, dst);
            }
        }
        1 => {
            let p = c.cpixel()?;
            for i in 0..n {
                set(i, p, dst);
            }
        }
        2..=16 => {
            let pal: Vec<[u8; 4]> = (0..sub).map(|_| c.cpixel()).collect::<Result<_, _>>()?;
            let bits = match sub {
                2 => 1,
                3 | 4 => 2,
                _ => 4,
            };
            for y in 0..th {
                let mut byte = 0u8;
                let mut left = 0;
                for x in 0..tw {
                    if left == 0 {
                        byte = c.u8()?;
                        left = 8;
                    }
                    left -= bits;
                    let idx = ((byte >> left) & ((1 << bits) - 1)) as usize;
                    set(y * tw + x, *pal.get(idx).ok_or("palette index out of range")?, dst);
                }
            }
        }
        128 => {
            let mut i = 0;
            while i < n {
                let p = c.cpixel()?;
                let run = c.run()?;
                for _ in 0..run.min(n - i) {
                    set(i, p, dst);
                    i += 1;
                }
            }
        }
        130..=255 => {
            let pal: Vec<[u8; 4]> = (0..sub - 128).map(|_| c.cpixel()).collect::<Result<_, _>>()?;
            let mut i = 0;
            while i < n {
                let b = c.u8()?;
                let p = *pal.get((b & 127) as usize).ok_or("palette index out of range")?;
                let run = if b & 128 != 0 { c.run()? } else { 1 };
                for _ in 0..run.min(n - i) {
                    set(i, p, dst);
                    i += 1;
                }
            }
        }
        other => return Err(format!("bad ZRLE tile type {other}")),
    }
    Ok(())
}
