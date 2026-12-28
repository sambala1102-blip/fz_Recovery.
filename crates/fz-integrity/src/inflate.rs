//! Giải nén DEFLATE (RFC 1951), đủ để kiểm CRC của entry ZIP.

/// Kết quả: dữ liệu giải nén và số byte nén đã dùng.
pub fn inflate(input: &[u8], limit: usize) -> Option<(Vec<u8>, usize)> {
    let mut bits = Bits {
        input,
        pos: 0,
        buffer: 0,
        count: 0,
    };
    let mut out = Vec::new();
    loop {
        let last = bits.take(1)? == 1;
        match bits.take(2)? {
            0 => stored(&mut bits, &mut out, limit)?,
            1 => {
                let (lit, dist) = fixed()?;
                block(&mut bits, &lit, &dist, &mut out, limit)?;
            }
            2 => {
                let (lit, dist) = dynamic(&mut bits)?;
                block(&mut bits, &lit, &dist, &mut out, limit)?;
            }
            _ => return None,
        }
        if last {
            // Trả lại các byte nguyên đã nạp sẵn mà chưa dùng.
            let unused = (bits.count / 8) as usize;
            return Some((out, bits.pos.checked_sub(unused)?));
        }
    }
}

struct Bits<'a> {
    input: &'a [u8],
    pos: usize,
    buffer: u32,
    count: u32,
}

impl Bits<'_> {
    /// Lấy `n` bit (n <= 16), bit thấp trước.
    fn take(&mut self, n: u32) -> Option<u32> {
        while self.count < n {
            let byte = *self.input.get(self.pos)?;
            self.buffer |= u32::from(byte).checked_shl(self.count)?;
            self.pos = self.pos.checked_add(1)?;
            self.count = self.count.checked_add(8)?;
        }
        let value = self.buffer & 1u32.checked_shl(n)?.wrapping_sub(1);
        self.buffer = self.buffer.checked_shr(n)?;
        self.count = self.count.checked_sub(n)?;
        Some(value)
    }
}

/// Bảng Huffman chuẩn tắc: số mã theo độ dài và ký hiệu theo thứ tự mã.
struct Huffman {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Option<Self> {
        let mut counts = [0u16; 16];
        for &len in lengths {
            let slot = counts.get_mut(usize::from(len))?;
            *slot = slot.checked_add(1)?;
        }
        counts[0] = 0;
        // Từ chối bảng mã thừa (over-subscribed).
        let mut left = 1i32;
        for &c in counts.iter().skip(1) {
            left = left.checked_mul(2)?.checked_sub(i32::from(c))?;
            if left < 0 {
                return None;
            }
        }
        let mut symbols = Vec::new();
        for len in 1..16u8 {
            for (symbol, &l) in lengths.iter().enumerate() {
                if l == len {
                    symbols.push(u16::try_from(symbol).ok()?);
                }
            }
        }
        Some(Self { counts, symbols })
    }

    fn decode(&self, bits: &mut Bits) -> Option<u16> {
        let (mut code, mut first, mut index) = (0u32, 0u32, 0u32);
        for &count in self.counts.iter().skip(1) {
            code |= bits.take(1)?;
            let count = u32::from(count);
            if code.checked_sub(first).is_some_and(|d| d < count) {
                let at = index.checked_add(code.checked_sub(first)?)?;
                return self.symbols.get(at as usize).copied();
            }
            index = index.checked_add(count)?;
            first = first.checked_add(count)?.checked_mul(2)?;
            code = code.checked_mul(2)?;
        }
        None
    }
}

fn stored(bits: &mut Bits, out: &mut Vec<u8>, limit: usize) -> Option<()> {
    // Bỏ phần dư để về biên byte.
    bits.take(bits.count % 8)?;
    let len = bits.take(16)?;
    let complement = bits.take(16)?;
    if len != (!complement & 0xFFFF) {
        return None;
    }
    if out.len().checked_add(len as usize)? > limit {
        return None;
    }
    for _ in 0..len {
        out.push(u8::try_from(bits.take(8)?).ok()?);
    }
    Some(())
}

fn fixed() -> Option<(Huffman, Huffman)> {
    let mut lengths = [8u8; 288];
    lengths.get_mut(144..256)?.fill(9);
    lengths.get_mut(256..280)?.fill(7);
    Some((Huffman::new(&lengths)?, Huffman::new(&[5u8; 30])?))
}

fn dynamic(bits: &mut Bits) -> Option<(Huffman, Huffman)> {
    const ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let literals = bits.take(5)?.checked_add(257)? as usize;
    let distances = bits.take(5)?.checked_add(1)? as usize;
    let codes = bits.take(4)?.checked_add(4)? as usize;
    let mut meta = [0u8; 19];
    for &slot in ORDER.iter().take(codes) {
        *meta.get_mut(slot)? = u8::try_from(bits.take(3)?).ok()?;
    }
    let meta = Huffman::new(&meta)?;
    let total = literals.checked_add(distances)?;
    let mut lengths = Vec::with_capacity(total);
    while lengths.len() < total {
        let symbol = meta.decode(bits)?;
        let (value, repeat) = match symbol {
            0..=15 => (u8::try_from(symbol).ok()?, 1),
            16 => (*lengths.last()?, bits.take(2)?.checked_add(3)?),
            17 => (0, bits.take(3)?.checked_add(3)?),
            _ => (0, bits.take(7)?.checked_add(11)?),
        };
        for _ in 0..repeat {
            lengths.push(value);
        }
    }
    if lengths.len() != total {
        return None;
    }
    let (lit, dist) = lengths.split_at(literals);
    Some((Huffman::new(lit)?, Huffman::new(dist)?))
}

fn block(
    bits: &mut Bits,
    lit: &Huffman,
    dist: &Huffman,
    out: &mut Vec<u8>,
    limit: usize,
) -> Option<()> {
    const LEN_BASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEN_EXTRA: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];
    loop {
        match lit.decode(bits)? {
            256 => return Some(()),
            symbol @ 0..=255 => {
                if out.len() >= limit {
                    return None;
                }
                out.push(u8::try_from(symbol).ok()?);
            }
            symbol => {
                let i = usize::from(symbol).checked_sub(257)?;
                let extra = bits.take(u32::from(*LEN_EXTRA.get(i)?))?;
                let length = usize::from(*LEN_BASE.get(i)?).checked_add(extra as usize)?;
                let d = usize::from(dist.decode(bits)?);
                let extra = bits.take(u32::from(*DIST_EXTRA.get(d)?))?;
                let back = usize::from(*DIST_BASE.get(d)?).checked_add(extra as usize)?;
                let from = out.len().checked_sub(back)?;
                if out.len().checked_add(length)? > limit {
                    return None;
                }
                for at in from..from.checked_add(length)? {
                    let byte = *out.get(at)?;
                    out.push(byte);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_and_fixed_blocks() {
        let stored = [1, 3, 0, 0xFC, 0xFF, b'a', b'b', b'c', 0xEE];
        assert_eq!(inflate(&stored, 100), Some((b"abc".to_vec(), 8)));
        // "hello" nén bằng Huffman cố định (zlib, raw).
        let fixed = [0xCB, 0x48, 0xCD, 0xC9, 0xC9, 0x07, 0x00];
        assert_eq!(inflate(&fixed, 100), Some((b"hello".to_vec(), 7)));
        assert_eq!(inflate(&fixed, 3), None);
    }

    #[test]
    fn never_panics_on_junk() {
        let mut state = 0x1234_5678u32;
        for len in 0..2000usize {
            let data: Vec<u8> = (0..len % 300)
                .map(|_| {
                    state ^= state << 13;
                    state ^= state >> 17;
                    state ^= state << 5;
                    state as u8
                })
                .collect();
            let _ = inflate(&data, 1 << 16);
        }
    }
}
