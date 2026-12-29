//! File đã xóa: từ MFT record còn sót và từ tên còn lại trong index thư mục.

use std::collections::{BTreeSet, HashMap, HashSet};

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

/// Record mà `reference` trỏ tới vẫn là đúng file đó (đang dùng hoặc vừa bị xoá).
fn same_file(catalog: &Catalog, reference: u64) -> bool {
    let wanted = sequence(reference);
    catalog
        .entries
        .get(&record_number(reference))
        .is_some_and(|e| {
            e.sequence == wanted || (!e.in_use && e.sequence == wanted.wrapping_add(1))
        })
}

/// Tên cho record đã xoá mà không còn $FILE_NAME. `None`: nhiều tên khác nhau, không đoán.
fn names_for_nameless(
    catalog: &Catalog,
    indexed: &[(u64, IndexEntry)],
) -> HashMap<u64, Option<(u64, String)>> {
    let mut names = HashMap::new();
    for (_, found) in indexed {
        let number = record_number(found.reference);
        let nameless = catalog
            .entries
            .get(&number)
            .is_some_and(|e| !e.in_use && e.name.is_none());
        if !nameless
            || found.file_name.namespace == fz_ntfs::name::NAMESPACE_DOS
            || !same_file(catalog, found.reference)
        {
            continue;
        }
        let value = (found.file_name.parent, found.file_name.name.clone());
        names
            .entry(number)
            .and_modify(|old: &mut Option<(u64, String)>| {
                if old.as_ref() != Some(&value) {
                    *old = None;
                }
            })
            .or_insert_with(|| Some(value.clone()));
    }
    names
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
    }
    // Entry index của mọi thư mục, đọc một lần.
    let indexed: Vec<(u64, IndexEntry)> = entries()
        .filter(|e| e.is_directory)
        .flat_map(|dir| {
            index_entries(volume, catalog, dir.number)
                .into_iter()
                .map(move |found| (dir.number, found))
        })
        .collect();
    let lost_names = names_for_nameless(catalog, &indexed);

    for entry in entries() {
        if entry.in_use || entry.is_directory || entry.number < FIRST_USER_RECORD {
            continue;
        }
        let a = assess(volume, catalog, bitmap, entry);
        let from_index = lost_names.get(&entry.number).and_then(Option::as_ref);
        let residual = match (&entry.name, from_index) {
            (None, None) => catalog.residual_name(volume, entry.number),
            _ => None,
        };
        let (path, path_complete) = match (&entry.name, from_index, &residual) {
            (Some(n), ..) | (None, None, Some(n)) => path_of(catalog, n.parent, &n.name),
            (None, Some((parent, name)), _) => path_of(catalog, *parent, name),
            (None, None, None) => (format!("{ORPHAN}\\record-{}", entry.number), false),
        };
        files.push(DeletedFile {
            status: a.status,
            path,
            path_complete,
            size: a.size,
            content_record: Some(entry.number),
            note: match (&entry.name, from_index, &residual) {
                (None, Some(_), _) => "tên lấy từ index thư mục; record không còn $FILE_NAME",
                (None, None, Some(_)) => "tên lấy từ phần dư của MFT record",
                _ => a.note,
            },
        });
    }

    let mut ghosts = BTreeSet::new();
    for (dir, found) in &indexed {
        let name = &found.file_name;
        // Tên 8.3 chỉ là bí danh của tên dài.
        if name.namespace == fz_ntfs::name::NAMESPACE_DOS
            || record_number(found.reference) < FIRST_USER_RECORD
            || known.contains(&(*dir, name.name.clone()))
        {
            continue;
        }
        // Record vẫn là của file này (đổi tên, di chuyển) thì không tính là mất.
        if !same_file(catalog, found.reference) {
            let (path, complete) = path_of(catalog, name.parent, &name.name);
            ghosts.insert((path, complete, found.size, found.reference));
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

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;
    use fz_ntfs::name::FileName;

    fn entry(reference: u64, name: &str) -> (u64, IndexEntry) {
        let file_name = FileName {
            parent: 5 | (5 << 48),
            name: name.to_string(),
            namespace: 1,
        };
        (
            5,
            IndexEntry {
                reference,
                file_name,
                size: 0,
                is_directory: false,
                slack: true,
            },
        )
    }

    #[test]
    fn names_only_when_sequence_matches_and_unambiguous() {
        let mut catalog = Catalog::default();
        for number in [40, 41, 42] {
            catalog.entries.insert(
                number,
                Entry {
                    number,
                    sequence: 2,
                    in_use: false,
                    is_directory: false,
                    name: None,
                    times: None,
                },
            );
        }
        let indexed = [
            entry(40 | (1 << 48), "đúng.txt"),
            entry(41 | (7 << 48), "đời trước.txt"),
            entry(42 | (1 << 48), "a"),
            entry(42 | (1 << 48), "b"),
        ];
        let names = names_for_nameless(&catalog, &indexed);
        assert_eq!(names[&40].as_ref().unwrap().1, "đúng.txt");
        assert!(!names.contains_key(&41));
        assert_eq!(names[&42], None);
    }
}
