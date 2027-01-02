//! Đọc bảng phân vùng MBR và GPT (cả bản backup). Chỉ đọc.

use fz_core::{bytes, u32_at, u64_at, u8_at, Error, Result};
use fz_integrity::crc32;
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
            (Err(_), Ok(b)) => {
                // Đĩa đổi từ GPT sang MBR có thể còn sót bảng GPT dự phòng ở cuối:
                // MBR có phân vùng thật thì MBR mới là bảng đang dùng.
                let current = mbr_auto(source);
                return if current.is_empty() { b } else { current };
            }
            (Err(_), Err(_)) => {}
        }
    }
    mbr_auto(source)
}

/// MBR không ghi kích thước sector. Đĩa 4Kn: LBA phải nhân 4096. Chỉ chọn 4096 khi
/// đó là cách duy nhất có boot sector nằm đúng đầu một phân vùng.
fn mbr_auto(source: &dyn StorageReader) -> Vec<Partition> {
    let boots = |list: &[Partition]| {
        list.iter()
            .filter(|p| sector(source, p.start, 512).is_ok_and(|s| is_volume_boot(&s)))
            .count()
    };
    let small = mbr(source, 512);
    if boots(&small) > 0 {
        return small;
    }
    let large = mbr(source, 4096);
    if boots(&large) > 0 {
        large
    } else {
        small
    }
}

fn is_volume_boot(s: &[u8]) -> bool {
    let at = |from: usize, tag: &[u8]| s.get(from..from.saturating_add(tag.len())) == Some(tag);
    s.get(510..512) == Some([0x55, 0xAA].as_slice())
        && (at(3, b"NTFS    ")
            || at(3, b"EXFAT   ")
            || at(3, b"-FVE-FS-")
            || at(54, b"FAT")
            || at(82, b"FAT32"))
}

/// Mọi mục của mọi bảng đọc được, kể cả bảng có thể đã cũ. Dùng để tìm volume:
/// nơi gọi phải kiểm tra boot sector tại từng offset.
pub fn read_all(source: &dyn StorageReader, sector_size: u64) -> Vec<Partition> {
    let mut found = mbr(source, sector_size);
    found.extend(gpt_at(source, sector_size, sector_size, "GPT").unwrap_or_default());
    if let Some(at) = source.len().checked_sub(sector_size) {
        found.extend(gpt_at(source, at, sector_size, "GPT-backup").unwrap_or_default());
    }
    found
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
mod stale_gpt_tests {
    use super::*;

    struct Memory(Vec<u8>);
    impl StorageReader for Memory {
        fn len(&self) -> u64 {
            self.0.len() as u64
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
            let data = usize::try_from(offset)
                .ok()
                .and_then(|at| self.0.get(at..))
                .unwrap_or(&[]);
            let n = data.len().min(buf.len());
            buf[..n].copy_from_slice(&data[..n]);
            Ok(n)
        }
    }

    /// MBR đang dùng (phân vùng tại LBA 64) và bảng GPT dự phòng cũ ở cuối đĩa.
    fn disk() -> Memory {
        let mut d = vec![0u8; 1 << 20];
        d[450] = 7;
        d[454..458].copy_from_slice(&64u32.to_le_bytes());
        d[458..462].copy_from_slice(&128u32.to_le_bytes());
        d[510..512].copy_from_slice(&[0x55, 0xAA]);
        let last = (d.len() / 512 - 1) as u64;
        let mut table = vec![0u8; 128 * 128];
        table[..16].fill(0x11);
        table[32..40].copy_from_slice(&1000u64.to_le_bytes());
        table[40..48].copy_from_slice(&1100u64.to_le_bytes());
        let at = (last - 32) as usize * 512;
        d[at..at + table.len()].copy_from_slice(&table);
        let mut h = [0u8; 92];
        h[..8].copy_from_slice(b"EFI PART");
        h[12..16].copy_from_slice(&92u32.to_le_bytes());
        h[72..80].copy_from_slice(&(last - 32).to_le_bytes());
        h[80..84].copy_from_slice(&128u32.to_le_bytes());
        h[84..88].copy_from_slice(&128u32.to_le_bytes());
        h[88..92].copy_from_slice(&crc32(&table).to_le_bytes());
        let crc = crc32(&h);
        h[16..20].copy_from_slice(&crc.to_le_bytes());
        let at = last as usize * 512;
        d[at..at + 92].copy_from_slice(&h);
        Memory(d)
    }

    /// MBR của đĩa sector 4096: LBA 16 là byte 65536.
    #[test]
    fn mbr_on_4096_byte_sectors() {
        let mut d = vec![0u8; 1 << 20];
        d[450] = 7;
        d[454..458].copy_from_slice(&16u32.to_le_bytes());
        d[458..462].copy_from_slice(&32u32.to_le_bytes());
        d[510..512].copy_from_slice(&[0x55, 0xAA]);
        let boot = 16 * 4096;
        d[boot + 3..boot + 11].copy_from_slice(b"NTFS    ");
        d[boot + 510..boot + 512].copy_from_slice(&[0x55, 0xAA]);
        let found = read_table(&Memory(d.clone()));
        assert_eq!((found[0].start, found[0].size), (65536, 32 * 4096));
        // Boot sector ở vị trí 512 byte thì giữ cách hiểu 512.
        d[8192 + 3..8192 + 11].copy_from_slice(b"NTFS    ");
        d[8192 + 510..8192 + 512].copy_from_slice(&[0x55, 0xAA]);
        assert_eq!(read_table(&Memory(d))[0].start, 8192);
    }

    #[test]
    fn stale_backup_gpt_does_not_hide_the_mbr() {
        let starts: Vec<(&str, u64)> = read_table(&disk())
            .iter()
            .map(|p| (p.scheme, p.start))
            .collect();
        assert_eq!(starts, [("MBR", 64 * 512)]);
        // Tìm volume vẫn xét cả hai.
        let all: Vec<u64> = read_all(&disk(), 512).iter().map(|p| p.start).collect();
        assert_eq!(all, [64 * 512, 1000 * 512]);
    }
}
