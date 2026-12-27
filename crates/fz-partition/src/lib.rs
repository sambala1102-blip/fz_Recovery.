//! Đọc bảng phân vùng MBR và GPT (cả bản backup). Chỉ đọc.

use fz_core::{bytes, u32_at, u64_at, u8_at, Error, Result};
use fz_storage::StorageReader;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Partition {
    /// "MBR", "GPT" hoặc "GPT-backup".
    pub scheme: &'static str,
    pub start: u64,
    pub size: u64,
    pub kind: String,
}

const MAX_GPT_ENTRIES: u32 = 1024;
const MAX_EBR_CHAIN: usize = 128;

/// CRC-32 (IEEE) theo đặc tả GPT.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn sector(source: &dyn StorageReader, offset: u64, len: usize) -> Result<Vec<u8>> {
    let mut buf = vec![0u8; len];
    source.read_exact_at(offset, &mut buf)?;
    Ok(buf)
}

fn gpt_at(
    source: &dyn StorageReader,
    offset: u64,
    sector_size: u64,
    scheme: &'static str,
) -> Result<Vec<Partition>> {
    const BAD: Error = Error::Invalid("GPT");
    let header = sector(source, offset, 512)?;
    if &bytes::<8>(&header, 0)? != b"EFI PART" {
        return Err(BAD);
    }
    let header_size = u32_at(&header, 12)? as usize;
    let mut copy = header.get(..header_size).ok_or(BAD)?.to_vec();
    copy.get_mut(16..20).ok_or(BAD)?.fill(0);
    if header_size < 92 || crc32(&copy) != u32_at(&header, 16)? {
        return Err(BAD);
    }
    let table = u64_at(&header, 72)?.checked_mul(sector_size).ok_or(BAD)?;
    let count = u32_at(&header, 80)?;
    let size = u32_at(&header, 84)?;
    if count > MAX_GPT_ENTRIES || !(128..=4096).contains(&size) {
        return Err(BAD);
    }
    let length = (count as usize).checked_mul(size as usize).ok_or(BAD)?;
    let entries = sector(source, table, length)?;
    if crc32(&entries) != u32_at(&header, 88)? {
        return Err(BAD);
    }
    let mut found = Vec::new();
    for entry in entries.chunks_exact(size as usize) {
        let kind = bytes::<16>(entry, 0)?;
        if kind == [0; 16] {
            continue;
        }
        let first = u64_at(entry, 32)?;
        let last = u64_at(entry, 40)?;
        let (Some(start), Some(len)) = (
            first.checked_mul(sector_size),
            last.checked_sub(first)
                .and_then(|n| n.checked_add(1))
                .and_then(|n| n.checked_mul(sector_size)),
        ) else {
            continue;
        };
        let kind = kind.iter().map(|b| format!("{b:02x}")).collect();
        found.push(Partition {
            scheme,
            start,
            size: len,
            kind,
        });
    }
    Ok(found)
}

fn mbr_entries(buf: &[u8]) -> Result<Vec<(u8, u64, u64)>> {
    if bytes::<2>(buf, 510)? != [0x55, 0xAA] {
        return Err(Error::Invalid("MBR"));
    }
    let mut out = Vec::new();
    for i in 0..4usize {
        let at = i.saturating_mul(16).saturating_add(446);
        let kind = u8_at(buf, at.saturating_add(4))?;
        let first = u64::from(u32_at(buf, at.saturating_add(8))?);
        let count = u64::from(u32_at(buf, at.saturating_add(12))?);
        if kind != 0 && count != 0 {
            out.push((kind, first, count));
        }
    }
    Ok(out)
}

fn mbr(source: &dyn StorageReader, sector_size: u64) -> Vec<Partition> {
    let mut found = Vec::new();
    let Ok(first_sector) = sector(source, 0, 512) else {
        return found;
    };
    // Boot sector của một volume cũng kết thúc bằng 55AA: không phải MBR.
    if first_sector.get(3..11) == Some(b"NTFS    ".as_slice()) {
        return found;
    }
    let add = |found: &mut Vec<Partition>, kind: u8, lba: u64, count: u64| {
        if let (Some(start), Some(size)) =
            (lba.checked_mul(sector_size), count.checked_mul(sector_size))
        {
            found.push(Partition {
                scheme: "MBR",
                start,
                size,
                kind: format!("{kind:#04x}"),
            });
        }
    };
    for (kind, lba, count) in mbr_entries(&first_sector).unwrap_or_default() {
        if kind == 0xEE {
            continue;
        }
        if !matches!(kind, 0x05 | 0x0F | 0x85) {
            add(&mut found, kind, lba, count);
            continue;
        }
        // Chuỗi EBR của extended partition; giới hạn để không lặp vô hạn.
        let mut next = lba;
        for _ in 0..MAX_EBR_CHAIN {
            let Some(at) = next.checked_mul(sector_size) else {
                break;
            };
            let Ok(entries) = sector(source, at, 512).and_then(|b| mbr_entries(&b)) else {
                break;
            };
            let mut link = None;
            for (kind, first, count) in entries {
                if matches!(kind, 0x05 | 0x0F | 0x85) {
                    link = lba.checked_add(first);
                } else if let Some(start) = next.checked_add(first) {
                    add(&mut found, kind, start, count);
                }
            }
            match link {
                Some(l) if l > next => next = l,
                _ => break,
            }
        }
    }
    found
}

/// Mọi phân vùng khai báo trong các bảng đọc được. Thử sector 512 rồi 4096.
pub fn read_table(source: &dyn StorageReader) -> Vec<Partition> {
    for sector_size in [512u64, 4096] {
        let primary = gpt_at(source, sector_size, sector_size, "GPT");
        let backup = source
            .len()
            .checked_sub(sector_size)
            .ok_or(Error::Invalid("nguồn quá nhỏ"))
            .and_then(|at| gpt_at(source, at, sector_size, "GPT-backup"));
        match (primary, backup) {
            (Ok(p), Ok(b)) => {
                // Chỉ liệt kê bản backup khi nó khác bản chính.
                let same = p.len() == b.len()
                    && p.iter()
                        .zip(&b)
                        .all(|(x, y)| x.start == y.start && x.size == y.size);
                return if same {
                    p
                } else {
                    p.into_iter().chain(b).collect()
                };
            }
            (Ok(p), Err(_)) => return p,
            (Err(_), Ok(b)) => return b,
            (Err(_), Err(_)) => {}
        }
    }
    mbr(source, 512)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_known_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }
}
