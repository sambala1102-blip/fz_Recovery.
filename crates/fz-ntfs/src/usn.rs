//! Nhật ký thay đổi `$Extend\$UsnJrnl:$J`: tên, thư mục cha và thời điểm xoá của file.
//! Chỉ có khi volume đã bật nhật ký. Không chứa nội dung file.

use fz_core::{u16_at, u32_at, u64_at};

use crate::catalog::Catalog;
use crate::name::record_number;
use crate::volume::Volume;

/// Record của thư mục `$Extend`.
pub const EXTEND: u64 = 11;
pub const REASON_FILE_DELETE: u32 = 0x200;
pub const ATTRIBUTE_DIRECTORY: u32 = 0x10;
/// Nhật ký mặc định vài chục MiB; chặn dữ liệu hỏng khai run khổng lồ.
const MAX_JOURNAL: u64 = 1 << 29;
const PAGE: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsnRecord {
    pub reference: u64,
    pub parent: u64,
    /// FILETIME.
    pub time: u64,
    pub reason: u32,
    pub attributes: u32,
    pub name: String,
}

/// `record` bắt đầu tại đầu một USN_RECORD_V2; trả về cả độ dài để bước tiếp.
fn parse_one(record: &[u8]) -> Option<(usize, UsnRecord)> {
    let length = u32_at(record, 0).ok()? as usize;
    if u16_at(record, 4).ok()? != 2 || u16_at(record, 6).ok()? != 0 {
        return None;
    }
    let record = record.get(..length).filter(|r| r.len() >= 60)?;
    let name_length = usize::from(u16_at(record, 56).ok()?);
    let name_start = usize::from(u16_at(record, 58).ok()?);
    let name = record.get(name_start..name_start.checked_add(name_length)?)?;
    if name_start < 60 || name.is_empty() || !name.len().is_multiple_of(2) {
        return None;
    }
    let units: Vec<u16> = name
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .collect();
    Some((
        length.checked_next_multiple_of(8)?,
        UsnRecord {
            reference: u64_at(record, 8).ok()?,
            parent: u64_at(record, 16).ok()?,
            time: u64_at(record, 32).ok()?,
            reason: u32_at(record, 40).ok()?,
            attributes: u32_at(record, 52).ok()?,
            name: String::from_utf16_lossy(&units),
        },
    ))
}

/// Bản ghi không vắt qua ranh giới trang 4 KiB.
pub fn parse(data: &[u8], found: &mut Vec<UsnRecord>) {
    for page in data.chunks(PAGE) {
        let mut at = 0usize;
        while let Some(rest) = page.get(at..).filter(|r| r.len() >= 60) {
            match parse_one(rest) {
                Some((length, record)) => {
                    found.push(record);
                    at = at.saturating_add(length);
                }
                None => at = at.saturating_add(8),
            }
        }
    }
}

/// Toàn bộ bản ghi còn trong nhật ký, cũ trước mới sau. Rỗng nếu volume không có.
pub fn read(volume: &Volume, catalog: &Catalog) -> Vec<UsnRecord> {
    let journal = catalog.entries.values().find(|e| {
        e.in_use
            && e.name
                .as_ref()
                .is_some_and(|n| n.name == "$UsnJrnl" && record_number(n.parent) == EXTEND)
    });
    let mut found = Vec::new();
    if let Some(Ok(Some(data))) = journal.map(|e| catalog.named_data(volume, e.number, "$J")) {
        volume.read_allocated(&data, MAX_JOURNAL, &mut |part| parse(part, &mut found));
    }
    found
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects, clippy::indexing_slicing)]
mod tests {
    use super::*;

    fn record(name: &str) -> Vec<u8> {
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut r = vec![0u8; (60 + name.len()).next_multiple_of(8)];
        let length = r.len() as u32;
        r[..4].copy_from_slice(&length.to_le_bytes());
        r[4] = 2;
        r[8] = 40;
        r[16] = 5;
        r[40..44].copy_from_slice(&REASON_FILE_DELETE.to_le_bytes());
        r[56..58].copy_from_slice(&(name.len() as u16).to_le_bytes());
        r[58] = 60;
        r[60..60 + name.len()].copy_from_slice(&name);
        r
    }

    #[test]
    fn reads_records_and_skips_damage() {
        let mut data = vec![0u8; 16];
        data.extend(record("ảnh.jpg"));
        let mut broken = record("x");
        broken[0..4].copy_from_slice(&u32::MAX.to_le_bytes());
        data.extend(broken);
        data.extend(record("b"));
        let mut found = Vec::new();
        parse(&data, &mut found);
        let names: Vec<&str> = found.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["ảnh.jpg", "b"]);
        assert_eq!(found[0].reference, 40);
        assert_eq!(found[0].reason, REASON_FILE_DELETE);
    }
}
