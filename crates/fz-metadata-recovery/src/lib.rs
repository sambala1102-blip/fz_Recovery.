//! File đã xóa: từ MFT record còn sót và từ tên còn lại trong index thư mục.

use std::collections::{BTreeSet, HashMap, HashSet};

use fz_core::{Allocation, Evidence, Mapping, Metadata, PathState, Status};
use fz_ntfs::catalog::{Bitmap, Catalog, Entry};
use fz_ntfs::index::{self, IndexEntry};
use fz_ntfs::logfile::{self, Removed};
use fz_ntfs::name::{record_number, sequence, FileName};
use fz_ntfs::record::{ATTR_INDEX_ALLOCATION, ATTR_INDEX_ROOT};
use fz_ntfs::usn::{self, UsnRecord};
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
    /// Chỉ mapping và allocation; tên và đường dẫn do nơi gọi điền.
    pub evidence: Evidence,
}

/// Đánh giá khả năng đọc lại nội dung của một record, trước khi đọc.
pub fn assess(volume: &Volume, catalog: &Catalog, bitmap: &Bitmap, entry: &Entry) -> Assessment {
    let data: Option<Data> = catalog.data(volume, entry.number).ok().flatten();
    let mut evidence = Evidence {
        metadata: Metadata::Record,
        may_complete: true,
        ..Evidence::default()
    };
    let (status, note) = match &data {
        None => (Status::MetadataOnly, "không đọc được $DATA"),
        Some(d) if volume.recoverable_len(d) < d.size() => {
            evidence.mapping = Mapping::Missing;
            (Status::Partial, "thiếu data run")
        }
        Some(Data::Resident(_)) => {
            evidence.mapping = Mapping::Resident;
            (Status::Complete, "nội dung nằm trong MFT record")
        }
        Some(d) => {
            evidence.mapping = Mapping::Full;
            let (used, total) = bitmap.allocated(d);
            evidence.allocation = match used {
                0 => Allocation::Free,
                u if u < total => Allocation::Partly,
                _ => Allocation::Allocated,
            };
            let note = match evidence.allocation {
                _ if entry.in_use => "record đang dùng; chưa kiểm được nội dung",
                Allocation::Free => "cluster đang trống, không chứng minh được là chưa bị ghi đè",
                Allocation::Partly => "một phần cluster đã cấp phát lại, có thể đã bị ghi đè",
                _ => "cluster đã cấp phát lại, có thể đã bị ghi đè",
            };
            (Status::Unverified, note)
        }
    };
    Assessment {
        status,
        note,
        size: data.map(|d| d.size()),
        evidence,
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
    pub evidence: Evidence,
    /// Thời điểm xoá (FILETIME), chỉ biết khi có `$UsnJrnl`.
    pub deleted_at: Option<u64>,
    pub note: &'static str,
}

/// Tên cũ của thư mục mà MFT record không còn giữ: từ index thư mục, `$LogFile`
/// và `$UsnJrnl`.
#[derive(Default)]
struct History {
    /// Record của `$Extend\$Deleted`: nơi Windows đổi tên tạm rồi mới xoá.
    deleted: HashSet<u64>,
    /// tham chiếu thư mục -> (tham chiếu cha, tên).
    dirs: HashMap<u64, (u64, String)>,
}

impl History {
    fn new(
        catalog: &Catalog,
        indexed: &[(u64, IndexEntry)],
        removed: &[Removed],
        journal: &[UsnRecord],
    ) -> Self {
        let deleted: HashSet<u64> = catalog
            .entries
            .values()
            .filter(|e| {
                e.name
                    .as_ref()
                    .is_some_and(|n| n.name == "$Deleted" && record_number(n.parent) == usn::EXTEND)
            })
            .map(|e| e.number)
            .collect();
        // Index cho nhiều tên khác nhau thì không đoán.
        let mut from_index: HashMap<u64, Option<(u64, String)>> = HashMap::new();
        for (_, found) in indexed {
            let name = &found.file_name;
            if !found.is_directory
                || name.namespace == fz_ntfs::name::NAMESPACE_DOS
                || deleted.contains(&record_number(name.parent))
            {
                continue;
            }
            let value = (name.parent, name.name.clone());
            from_index
                .entry(found.reference)
                .and_modify(|old| {
                    if old.as_ref() != Some(&value) {
                        *old = None;
                    }
                })
                .or_insert_with(|| Some(value.clone()));
        }
        let mut dirs: HashMap<u64, (u64, String)> = from_index
            .into_iter()
            .filter_map(|(reference, value)| Some((reference, value?)))
            .collect();
        // Hai nhật ký theo thứ tự thời gian: tên mới nhất thắng, `$UsnJrnl` sau cùng.
        for r in removed {
            if r.is_directory && !deleted.contains(&record_number(r.parent)) {
                dirs.insert(r.reference, (r.parent, r.name.clone()));
            }
        }
        for r in journal {
            if r.attributes & usn::ATTRIBUTE_DIRECTORY != 0
                && !deleted.contains(&record_number(r.parent))
            {
                dirs.insert(r.reference, (r.parent, r.name.clone()));
            }
        }
        Self { deleted, dirs }
    }

    fn in_deleted(&self, name: &FileName) -> bool {
        self.deleted.contains(&record_number(name.parent))
    }
}

/// Đi ngược thư mục cha xa nhất có thể.
fn path_of(catalog: &Catalog, history: &History, parent: u64, name: &str) -> (String, bool) {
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
        let current = catalog
            .parent(reference)
            .and_then(|dir| dir.name.as_ref())
            .filter(|n| !history.in_deleted(n));
        let (next, part) = match (current, history.dirs.get(&reference)) {
            (Some(n), _) => (n.parent, &n.name),
            (None, Some((parent, name))) => (*parent, name),
            (None, None) => break false,
        };
        parts.push(part.clone());
        reference = next;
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

fn path_state(complete: bool) -> PathState {
    if complete {
        PathState::Full
    } else {
        PathState::Broken
    }
}

/// Bằng chứng của một mục chỉ còn tên.
fn name_only(complete: bool) -> Evidence {
    Evidence {
        metadata: Metadata::NameOnly,
        path: path_state(complete),
        ..Evidence::default()
    }
}

/// Mọi file còn in-use của một volume đã mất (bị xóa phân vùng hoặc bị tạo đè).
///
/// $Bitmap ở đây là của volume cũ, không biết gì về dữ liệu ghi sau này, nên không
/// ghi nhận tình trạng cấp phát.
pub fn live_files(volume: &Volume, catalog: &Catalog, bitmap: &Bitmap) -> Vec<DeletedFile> {
    let mut numbers: Vec<u64> = catalog.entries.keys().copied().collect();
    numbers.sort_unstable();
    let mut files = Vec::new();
    for entry in numbers.iter().filter_map(|n| catalog.entries.get(n)) {
        if !entry.in_use || entry.is_directory || entry.number < FIRST_USER_RECORD {
            continue;
        }
        let (path, path_complete) = match &entry.name {
            Some(n) => path_of(catalog, &History::default(), n.parent, &n.name),
            None => (format!("{ORPHAN}\\record-{}", entry.number), false),
        };
        // $Extend là metadata của NTFS.
        if path.starts_with("$Extend\\") {
            continue;
        }
        let a = assess(volume, catalog, bitmap, entry);
        let evidence = Evidence {
            path: path_state(path_complete),
            allocation: Allocation::Unknown,
            ..a.evidence
        };
        files.push(DeletedFile {
            status: a.status,
            path,
            path_complete,
            size: a.size,
            content_record: Some(entry.number),
            evidence,
            deleted_at: None,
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
    let journal = usn::read(volume, catalog);
    let removed = logfile::read(volume);
    let history = History::new(catalog, &indexed, &removed, &journal);
    // Lần cuối nhật ký thấy từng file: nơi nằm trước khi xoá, và thời điểm xoá.
    let mut logged: HashMap<u64, Logged> = HashMap::new();
    for r in &journal {
        if r.attributes & usn::ATTRIBUTE_DIRECTORY != 0 {
            continue;
        }
        let file = logged.entry(r.reference).or_default();
        if !history.deleted.contains(&record_number(r.parent)) {
            file.place = Some((r.parent, r.name.clone()));
        }
        if r.reason & usn::REASON_FILE_DELETE != 0 {
            file.deleted_at = Some(r.time);
        }
    }

    for entry in entries() {
        if entry.in_use || entry.is_directory || entry.number < FIRST_USER_RECORD {
            continue;
        }
        let a = assess(volume, catalog, bitmap, entry);
        // Tên tạm trong $Deleted không phải tên của người dùng.
        let own = entry.name.as_ref().filter(|n| !history.in_deleted(n));
        // Sequence đã tăng một khi xoá.
        let reference = entry.number | u64::from(entry.sequence.wrapping_sub(1)) << 48;
        let journal_file = logged.get(&reference);
        let from_index = lost_names.get(&entry.number).and_then(Option::as_ref);
        let from_journal = journal_file.and_then(|f| f.place.as_ref());
        let residual = match (own, from_index, from_journal) {
            (None, None, None) => catalog.residual_name(volume, entry.number),
            _ => None,
        };
        let (path, path_complete) = match (own, from_index.or(from_journal), &residual) {
            (Some(n), ..) | (None, None, Some(n)) => path_of(catalog, &history, n.parent, &n.name),
            (None, Some((parent, name)), _) => path_of(catalog, &history, *parent, name),
            (None, None, None) => (format!("{ORPHAN}\\record-{}", entry.number), false),
        };
        files.push(DeletedFile {
            status: a.status,
            path,
            path_complete,
            size: a.size,
            content_record: Some(entry.number),
            evidence: Evidence {
                path: path_state(path_complete),
                ..a.evidence
            },
            deleted_at: journal_file.and_then(|f| f.deleted_at),
            note: match (own, from_index, from_journal, &residual) {
                (None, Some(_), ..) => "tên lấy từ index thư mục; record không còn $FILE_NAME",
                (None, None, Some(_), _) => "tên lấy từ $UsnJrnl; record không còn $FILE_NAME",
                (None, None, None, Some(_)) => "tên lấy từ phần dư của MFT record",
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
            let (path, complete) = path_of(catalog, &history, name.parent, &name.name);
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
            evidence: name_only(path_complete),
            deleted_at: None,
            note: "chỉ còn tên trong index thư mục (record đã bị dùng lại)",
        });
    }

    // File đã xoá mà record đã thuộc về file khác: hai nhật ký có thể vẫn còn tên.
    let mut listed: HashMap<String, usize> = files
        .iter()
        .enumerate()
        .map(|(i, f)| (f.path.clone(), i))
        .collect();
    let mut references: Vec<u64> = logged.keys().copied().collect();
    references.sort_unstable();
    for reference in references {
        let Some(Logged {
            place: Some((parent, name)),
            deleted_at: Some(time),
        }) = logged.get(&reference)
        else {
            continue;
        };
        if record_number(reference) < FIRST_USER_RECORD
            || same_file(catalog, reference)
            || known.contains(&(record_number(*parent), name.clone()))
        {
            continue;
        }
        let (path, path_complete) = path_of(catalog, &history, *parent, name);
        if path.starts_with("$Extend\\") {
            continue;
        }
        if let Some(&i) = listed.get(&path) {
            // Đã có từ index: chỉ bổ sung thời điểm xoá.
            if let Some(file) = files.get_mut(i).filter(|f| f.content_record.is_none()) {
                file.deleted_at = file.deleted_at.max(Some(*time));
            }
            continue;
        }
        listed.insert(path.clone(), files.len());
        files.push(DeletedFile {
            status: Status::MetadataOnly,
            path,
            path_complete,
            size: None,
            content_record: None,
            evidence: name_only(path_complete),
            deleted_at: Some(*time),
            note: "chỉ còn tên trong $UsnJrnl (record đã bị dùng lại)",
        });
    }
    // Tên cuối cùng của mỗi file theo `$LogFile`; có cả kích thước.
    let mut last: HashMap<u64, &Removed> = HashMap::new();
    for r in &removed {
        if !r.is_directory && !history.deleted.contains(&record_number(r.parent)) {
            last.insert(r.reference, r);
        }
    }
    let mut references: Vec<u64> = last.keys().copied().collect();
    references.sort_unstable();
    for r in references.iter().filter_map(|n| last.get(n)) {
        if record_number(r.reference) < FIRST_USER_RECORD
            || same_file(catalog, r.reference)
            || known.contains(&(record_number(r.parent), r.name.clone()))
        {
            continue;
        }
        let (path, path_complete) = path_of(catalog, &history, r.parent, &r.name);
        if path.starts_with("$Extend\\") {
            continue;
        }
        if let Some(&i) = listed.get(&path) {
            // Đã có từ `$UsnJrnl`: bổ sung kích thước.
            if let Some(file) = files.get_mut(i).filter(|f| f.content_record.is_none()) {
                file.size = file.size.or(Some(r.size));
            }
            continue;
        }
        listed.insert(path.clone(), files.len());
        files.push(DeletedFile {
            status: Status::MetadataOnly,
            path,
            path_complete,
            size: Some(r.size),
            content_record: None,
            evidence: name_only(path_complete),
            deleted_at: None,
            note: "chỉ còn tên trong $LogFile (record đã bị dùng lại)",
        });
    }
    files
}

#[derive(Default)]
struct Logged {
    place: Option<(u64, String)>,
    deleted_at: Option<u64>,
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;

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

    #[test]
    fn folder_renamed_into_deleted_gets_its_name_back() {
        let at = |number: u64, seq: u64| number | seq << 48;
        let dir = |number, sequence, in_use, parent, name: &str| Entry {
            number,
            sequence,
            in_use,
            is_directory: true,
            name: Some(FileName {
                parent,
                name: name.to_string(),
                namespace: 1,
            }),
            times: None,
        };
        let mut catalog = Catalog::default();
        for e in [
            dir(29, 1, true, at(11, 11), "$Deleted"),
            // Thư mục đã xoá: còn tên tạm, sequence đã tăng.
            dir(39, 2, false, at(29, 1), "000100000000002775C247BE"),
            dir(40, 1, true, at(5, 5), "Tài liệu"),
        ] {
            catalog.entries.insert(e.number, e);
        }
        let (_, mut old) = entry(at(39, 1), "Năm 2025");
        old.is_directory = true;
        old.file_name.parent = at(40, 1);
        let history = History::new(&catalog, &[(40, old)], &[], &[]);
        assert_eq!(
            path_of(&catalog, &history, at(39, 1), "a.txt"),
            ("Tài liệu\\Năm 2025\\a.txt".to_string(), true)
        );
        let empty = History::new(&catalog, &[], &[], &[]);
        assert_eq!(
            path_of(&catalog, &empty, at(39, 1), "a.txt"),
            ("$Orphan\\a.txt".to_string(), false)
        );
    }
}
