//! `$LogFile`: khi một tên bị gỡ khỏi index thư mục, nhật ký giữ nguyên mục index cũ
//! (dữ liệu undo) gồm tham chiếu file, thư mục cha, tên và kích thước.
//!
//! Chỉ đọc hai thao tác xoá mục index; không chạy lại hay hoàn tác nhật ký. Nhật ký ghi
//! vòng nên chỉ còn những thay đổi gần đây. Không chứa nội dung file.

use fz_core::{u16_at, u32_at, u64_at};

use crate::name;
use crate::record;
use crate::volume::Volume;

const LOGFILE: u64 = 2;
const PAGE: usize = 4096;
/// Đầu trang RCRD của trang 4 KiB.
const PAGE_HEADER: usize = 64;
const MAX_LOG: u64 = 1 << 28;
/// Phần đầu cố định của một bản ghi nhật ký, trước dữ liệu của thao tác.
const RECORD_HEADER: usize = 48;
const DELETE_INDEX_ROOT: u16 = 0x0D;
const DELETE_INDEX_ALLOCATION: u16 = 0x0F;
/// Cờ thư mục trong `$FILE_NAME`.
const DIRECTORY: u32 = 0x1000_0000;

/// Một tên đã bị gỡ khỏi index (xoá, hoặc đổi tên).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removed {
    /// Thứ tự trong nhật ký.
    pub lsn: u64,
    pub reference: u64,
    pub parent: u64,
    pub name: String,
    pub size: u64,
    pub is_directory: bool,
}

/// Mục index nằm trong dữ liệu undo.
fn index_entry(lsn: u64, data: &[u8]) -> Option<Removed> {
    let reference = u64_at(data, 0).ok()?;
    let key_length = usize::from(u16_at(data, 10).ok()?);
    let key = data.get(16..16usize.checked_add(key_length)?)?;
    let file_name = name::parse_plausible(key)?;
    if reference == 0 || file_name.namespace == name::NAMESPACE_DOS {
        return None;
    }
    Some(Removed {
        lsn,
        reference,
        parent: file_name.parent,
        name: file_name.name,
        size: u64_at(key, 48).ok()?,
        is_directory: u32_at(key, 56).ok()? & DIRECTORY != 0,
    })
}

/// Bản ghi bắt đầu tại đầu `data`: (độ dài đã làm tròn, tên bị gỡ nếu có).
fn log_record(data: &[u8]) -> Option<(usize, Option<Removed>)> {
    let lsn = u64_at(data, 0).ok()?;
    let length = u32_at(data, 24).ok()? as usize;
    // Loại 1: bản ghi cập nhật.
    if lsn == 0 || u32_at(data, 32).ok()? != 1 || !(40..=65536).contains(&length) {
        return None;
    }
    let body = data.get(RECORD_HEADER..RECORD_HEADER.checked_add(length)?)?;
    let redo = u16_at(body, 0).ok()?;
    let undo = u16_at(body, 2).ok()?;
    if redo > 0x25 || undo > 0x25 {
        return None;
    }
    let removed = if redo == DELETE_INDEX_ROOT || redo == DELETE_INDEX_ALLOCATION {
        let offset = usize::from(u16_at(body, 8).ok()?);
        let size = usize::from(u16_at(body, 10).ok()?);
        offset
            .checked_add(size)
            .and_then(|end| body.get(offset..end))
            .and_then(|entry| index_entry(lsn, entry))
    } else {
        None
    };
    let step = RECORD_HEADER
        .checked_add(length)?
        .checked_next_multiple_of(8)?;
    Some((step, removed))
}

/// Phần dữ liệu của mọi trang RCRD còn đọc được, nối theo thứ tự trên đĩa (bản ghi
/// dài có thể vắt sang trang sau).
fn pages(log: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for page in log.as_chunks::<PAGE>().0 {
        if !page.starts_with(b"RCRD") {
            continue;
        }
        let mut fixed = page.to_vec();
        if record::apply_fixup(&mut fixed).is_ok() {
            out.extend_from_slice(fixed.get(PAGE_HEADER..).unwrap_or_default());
        }
    }
    out
}

fn scan(data: &[u8]) -> Vec<Removed> {
    let mut found = Vec::new();
    let mut at = 0usize;
    while let Some(rest) = data.get(at..).filter(|r| r.len() >= RECORD_HEADER) {
        match log_record(rest) {
            Some((step, removed)) => {
                found.extend(removed);
                at = at.saturating_add(step);
            }
            None => at = at.saturating_add(8),
        }
    }
    found.sort_by_key(|r| r.lsn);
    found
}

/// Các tên đã bị gỡ còn trong nhật ký, cũ trước mới sau.
pub fn read(volume: &Volume) -> Vec<Removed> {
    let Some(data) = volume.read_record(LOGFILE).ok().flatten().and_then(|buf| {
        let rec = record::parse(&buf).ok()?;
        let a = rec
            .attributes
            .iter()
            .find(|a| a.type_code == record::ATTR_DATA && !a.named)?;
        let record::Body::NonResident { data_size, .. } = a.body else {
            return None;
        };
        let runs = a.runs(volume.boot.total_clusters()).ok()?;
        Some(crate::volume::Data::Mapped {
            runs,
            size: data_size.min(MAX_LOG),
            initialized: data_size.min(MAX_LOG),
            unit: 0,
        })
    }) else {
        return Vec::new();
    };
    let mut log = Vec::new();
    // Đọc được tới đâu dùng tới đó.
    let _ = volume.copy_data(&data, &mut log);
    scan(&pages(&log))
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects, clippy::indexing_slicing)]
mod tests {
    use super::*;

    fn removal(lsn: u64, name: &str) -> Vec<u8> {
        let units: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut key = vec![0u8; 0x42];
        key[..8].copy_from_slice(&(5u64 | 5 << 48).to_le_bytes());
        for at in [8, 16, 24, 32] {
            key[at..at + 8].copy_from_slice(&133_000_000_000_000_000u64.to_le_bytes());
        }
        key[48..56].copy_from_slice(&1234u64.to_le_bytes());
        key[0x40] = (units.len() / 2) as u8;
        key[0x41] = 1;
        key.extend(units);
        let mut entry = vec![0u8; 16];
        entry[..8].copy_from_slice(&(40u64 | 1 << 48).to_le_bytes());
        entry[10..12].copy_from_slice(&(key.len() as u16).to_le_bytes());
        entry.extend(key);

        let mut body = vec![0u8; 40];
        body[0] = 0x0F;
        body[2] = 0x0E;
        body[8] = 40;
        body[10..12].copy_from_slice(&(entry.len() as u16).to_le_bytes());
        body.extend(entry);
        body.resize(body.len().next_multiple_of(8), 0);
        let mut record = vec![0u8; RECORD_HEADER];
        record[..8].copy_from_slice(&lsn.to_le_bytes());
        record[24..28].copy_from_slice(&(body.len() as u32).to_le_bytes());
        record[32] = 1;
        record.extend(body);
        record
    }

    #[test]
    fn reads_removed_index_entries_in_log_order() {
        let mut data = vec![0u8; 24];
        data.extend(removal(9, "sau.txt"));
        data.extend(removal(7, "trước.txt"));
        // Bản ghi bị cắt cụt không làm hỏng phần còn lại.
        data.extend(&removal(8, "cụt")[..60]);
        let found = scan(&data);
        let names: Vec<&str> = found.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["trước.txt", "sau.txt"]);
        assert_eq!((found[0].reference, found[0].size), (40 | 1 << 48, 1234));
        assert!(!found[0].is_directory);
    }
}
