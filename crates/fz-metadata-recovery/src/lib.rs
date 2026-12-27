//! File đã xóa: từ MFT record còn sót và từ tên còn lại trong index thư mục.

use std::collections::{BTreeSet, HashSet};

use fz_core::Status;
use fz_ntfs::catalog::{Bitmap, Catalog, Entry};
use fz_ntfs::index::{self, IndexEntry};
use fz_ntfs::name::{record_number, sequence};
use fz_ntfs::record::{ATTR_INDEX_ALLOCATION, ATTR_INDEX_ROOT};
use fz_ntfs::volume::{Data, Volume};

/// Record 0..24 dành cho metadata của NTFS.
const FIRST_USER_RECORD: u64 = 24;
const ROOT: u64 = 5;
const MAX_INDEX_BYTES: u64 = 1 << 28;
/// Gốc ảo cho file không còn đủ chuỗi thư mục cha.
pub const ORPHAN: &str = "$Orphan";

pub struct Assessment {
    pub status: Status,
    pub note: &'static str,
    pub size: Option<u64>,
}

/// Đánh giá khả năng đọc lại nội dung của một record.
pub fn assess(volume: &Volume, catalog: &Catalog, bitmap: &Bitmap, entry: &Entry) -> Assessment {
    let data: Option<Data> = catalog.data(volume, entry.number).ok().flatten();
    let (status, note) = match &data {
        None => (Status::MetadataOnly, "không đọc được $DATA"),
        Some(d) if volume.recoverable_len(d) < d.size() => (Status::Partial, "thiếu data run"),
        Some(_) if entry.in_use => (Status::Complete, "record đang dùng"),
        Some(Data::Resident(_)) => (
            Status::Complete,
            "nội dung nằm trong record chưa tái sử dụng",
        ),
        Some(d) => match bitmap.allocated(d) {
            (0, _) => (
                Status::Unverified,
                "cluster đang trống, không chứng minh được là chưa bị ghi đè",
            ),
            (used, total) if used < total => (Status::Partial, "một phần cluster đã cấp phát lại"),
            _ => (Status::Corrupted, "cluster đã cấp phát lại"),
        },
    };
    Assessment {
        status,
        note,
        size: data.map(|d| d.size()),
    }
}

#[derive(Debug)]
pub struct DeletedFile {
    pub status: Status,
    /// Đường dẫn từ gốc volume, ngăn cách bằng `\`.
    pub path: String,
    /// `false` nếu chuỗi thư mục cha bị đứt (đường dẫn bắt đầu bằng `$Orphan`).
    pub path_complete: bool,
    pub size: Option<u64>,
    /// `None` khi chỉ còn tên trong index.
    pub content_record: Option<u64>,
    pub note: &'static str,
}

/// Đi ngược thư mục cha xa nhất có thể.
fn path_of(catalog: &Catalog, parent: u64, name: &str) -> (String, bool) {
    let mut parts = vec![name.to_string()];
    let mut reference = parent;
    let mut seen = HashSet::new();
    let complete = loop {
        if record_number(reference) == ROOT {
            break true;
        }
        if !seen.insert(record_number(reference)) {
            break false;
        }
        let Some(dir) = catalog.parent(reference) else {
            break false;
        };
        let Some(file_name) = &dir.name else {
            break false;
        };
        parts.push(file_name.name.clone());
        reference = file_name.parent;
    };
    if !complete {
        parts.push(ORPHAN.to_string());
    }
    parts.reverse();
    (parts.join("\\"), complete)
}

fn index_entries(volume: &Volume, catalog: &Catalog, dir: u64) -> Vec<IndexEntry> {
    let mut found = Vec::new();
    if let Ok(Some(Data::Resident(value))) = catalog.stream(volume, dir, ATTR_INDEX_ROOT, true) {
        found.extend(index::parse_root(&value, dir).unwrap_or_default());
    }
    let Ok(Some(data)) = catalog.stream(volume, dir, ATTR_INDEX_ALLOCATION, true) else {
        return found;
    };
    let size = volume.boot.index_record_size as usize;
    if data.size() > MAX_INDEX_BYTES || size == 0 {
        return found;
    }
    let mut bytes = Vec::new();
    // Đọc được tới đâu dùng tới đó.
    let _ = volume.copy_data(&data, &mut bytes);
    for record in bytes.chunks_exact_mut(size) {
        found.extend(index::parse_record(record, dir).unwrap_or_default());
    }
    found
}

/// Mọi file còn in-use của một volume đã mất (bị xóa phân vùng hoặc bị tạo đè).
///
/// $Bitmap ở đây là của volume cũ, không biết gì về dữ liệu ghi sau này, nên nội dung
/// non-resident chỉ được coi là `Unverified`.
pub fn live_files(volume: &Volume, catalog: &Catalog, bitmap: &Bitmap) -> Vec<DeletedFile> {
    let mut numbers: Vec<u64> = catalog.entries.keys().copied().collect();
    numbers.sort_unstable();
    let mut files = Vec::new();
    for entry in numbers.iter().filter_map(|n| catalog.entries.get(n)) {
        if !entry.in_use || entry.is_directory || entry.number < FIRST_USER_RECORD {
            continue;
        }
        let (path, path_complete) = match &entry.name {
            Some(n) => path_of(catalog, n.parent, &n.name),
            None => (format!("{ORPHAN}\\record-{}", entry.number), false),
        };
        // $Extend là metadata của NTFS.
        if path.starts_with("$Extend\\") {
            continue;
        }
        let mut a = assess(volume, catalog, bitmap, entry);
        let resident = matches!(
            catalog.data(volume, entry.number),
            Ok(Some(Data::Resident(_)))
        );
        if a.status == Status::Complete && !resident {
            a.status = Status::Unverified;
            a.note = "mapping đầy đủ, không chứng minh được là chưa bị ghi đè";
        }
        files.push(DeletedFile {
            status: a.status,
            path,
            path_complete,
            size: a.size,
            content_record: Some(entry.number),
            note: a.note,
        });
    }
    files
}

pub fn scan(volume: &Volume, catalog: &Catalog, bitmap: &Bitmap) -> Vec<DeletedFile> {
    let mut numbers: Vec<u64> = catalog.entries.keys().copied().collect();
    numbers.sort_unstable();
    let mut files = Vec::new();
    let mut known: HashSet<(u64, String)> = HashSet::new();
    let entries = || numbers.iter().filter_map(|n| catalog.entries.get(n));

    for entry in entries() {
        if let Some(n) = &entry.name {
            known.insert((record_number(n.parent), n.name.clone()));
        }
        if entry.in_use || entry.is_directory || entry.number < FIRST_USER_RECORD {
            continue;
        }
        let (path, path_complete) = match &entry.name {
            Some(n) => path_of(catalog, n.parent, &n.name),
            None => (format!("{ORPHAN}\\record-{}", entry.number), false),
        };
        let a = assess(volume, catalog, bitmap, entry);
        files.push(DeletedFile {
            status: a.status,
            path,
            path_complete,
            size: a.size,
            content_record: Some(entry.number),
            note: a.note,
        });
    }

    let mut ghosts = BTreeSet::new();
    for dir in entries().filter(|e| e.is_directory) {
        for found in index_entries(volume, catalog, dir.number) {
            let name = &found.file_name;
            // Tên 8.3 chỉ là bí danh của tên dài.
            if name.namespace == fz_ntfs::name::NAMESPACE_DOS
                || record_number(found.reference) < FIRST_USER_RECORD
                || known.contains(&(dir.number, name.name.clone()))
            {
                continue;
            }
            // Record vẫn là của file này (đổi tên, di chuyển) thì không tính là mất.
            let wanted = sequence(found.reference);
            let still_there = catalog
                .entries
                .get(&record_number(found.reference))
                .is_some_and(|e| {
                    e.sequence == wanted || (!e.in_use && e.sequence == wanted.wrapping_add(1))
                });
            if !still_there {
                let (path, complete) = path_of(catalog, name.parent, &name.name);
                ghosts.insert((path, complete, found.size, found.reference));
            }
        }
    }
    let mut last = None;
    for (path, path_complete, size, _) in ghosts {
        if last.as_ref() == Some(&path) {
            continue;
        }
        last = Some(path.clone());
        files.push(DeletedFile {
            status: Status::MetadataOnly,
            path,
            path_complete,
            size: Some(size),
            content_record: None,
            note: "chỉ còn tên trong index thư mục (record đã bị dùng lại)",
        });
    }
    files
}
