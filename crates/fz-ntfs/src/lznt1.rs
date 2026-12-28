//! Giải nén LZNT1 (nén file của NTFS).

use fz_core::{Error, Result};

const CHUNK: usize = 4096;

/// Giải nén một đơn vị thành đúng `size` byte (phần thiếu là 0).
pub fn decompress(input: &[u8], size: usize) -> Result<Vec<u8>> {
    const BAD: Error = Error::Invalid("dữ liệu nén LZNT1");
    let mut out = Vec::with_capacity(size);
    let mut at = 0usize;
    while out.len() < size {
        let Some(&[low, high]) = input.get(at..at.saturating_add(2)) else {
            break;
        };
        let header = u16::from_le_bytes([low, high]);
        if header == 0 {
            break;
        }
        let length = usize::from(header & 0x0FFF).saturating_add(1);
        let start = at.saturating_add(2);
        at = start.saturating_add(length);
        let chunk = input.get(start..at).ok_or(BAD)?;
        // Mỗi chunk ứng với đúng một khối 4 KiB của dữ liệu gốc.
        let base = out.len().next_multiple_of(CHUNK);
        if base >= size {
            break;
        }
        out.resize(base, 0);
        if header & 0x8000 == 0 {
            out.extend_from_slice(chunk);
        } else {
            expand(chunk, &mut out, base).ok_or(BAD)?;
        }
    }
    out.resize(size, 0);
    Ok(out)
}

fn expand(chunk: &[u8], out: &mut Vec<u8>, base: usize) -> Option<()> {
    let mut at = 0usize;
    while at < chunk.len() {
        let flags = *chunk.get(at)?;
        at = at.checked_add(1)?;
        for bit in 0..8 {
            if at >= chunk.len() {
                break;
            }
            if flags >> bit & 1 == 0 {
                out.push(*chunk.get(at)?);
                at = at.checked_add(1)?;
            } else {
                let pair = chunk.get(at..at.checked_add(2)?)?;
                let token = u16::from_le_bytes(pair.try_into().ok()?);
                at = at.checked_add(2)?;
                // Số bit dành cho khoảng lùi tăng theo vị trí trong chunk.
                let position = out.len().checked_sub(base)?.checked_sub(1)?;
                let mut shift = 12u32;
                let mut probe = position;
                while probe >= 0x10 {
                    shift = shift.checked_sub(1)?;
                    probe >>= 1;
                }
                let mask = 1u16.checked_shl(shift)?.checked_sub(1)?;
                let length = usize::from(token & mask).checked_add(3)?;
                let back = usize::from(token.checked_shr(shift)?).checked_add(1)?;
                let from = out.len().checked_sub(back).filter(|&f| f >= base)?;
                for i in from..from.checked_add(length)? {
                    let byte = *out.get(i)?;
                    out.push(byte);
                }
            }
            if out.len().checked_sub(base)? > CHUNK {
                return None;
            }
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literals_and_back_reference() {
        // "abc" rồi sao chép 6 byte, lùi 3: "abcabcabc".
        let data = [0x05, 0xB0, 0x08, b'a', b'b', b'c', 0x03, 0x20];
        assert_eq!(&decompress(&data, 9).unwrap(), b"abcabcabc");
    }

    #[test]
    fn rejects_reference_before_chunk_and_never_panics() {
        assert!(decompress(&[0x02, 0xB0, 0x01, 0x00, 0x00], 16).is_err());
        let base = [0x05, 0xB0, 0x08, b'a', b'b', b'c', 0x03, 0x20];
        for at in 0..base.len() {
            for v in 0..=255u8 {
                let mut d = base;
                d[at] = v;
                let _ = decompress(&d, 65536);
            }
        }
    }
}
