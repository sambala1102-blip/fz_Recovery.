//! Tìm và ghép $I/$R, cả record đã xóa.

pub mod index_file;

use std::collections::{BTreeMap, HashMap, HashSet};

use fz_core::{Evidence, Mapping, Metadata, PathState, Status};
use fz_metadata_recovery::DeletedFile;
use fz_ntfs::catalog::{Bitmap, Catalog, Entry};
use fz_ntfs::name::record_number;
use fz_ntfs::volume::Volume;
use index_file::IndexInfo;

/// $I lớn nhất hợp lệ.
const MAX_INDEX: u64 = 0x1C + 2 * 32768;

#[derive(Debug)]
pub struct Item {
    pub status: Status,
    /// Đường dẫn gốc theo $I (kèm phần con nếu $R là thư mục).
    pub original_path: Option<String>,
    pub info: Option<IndexInfo>,
    pub index_record: Option<u64>,
    pub content_record: Option<u64>,
    pub evidence: Evidence,
    /// Record nội dung đã bị đánh dấu xóa.
    pub deleted: bool,
    pub note: &'static str,
}

impl Item {
    fn new(status: Status, note: &'static str) -> Self {
        Item {
            status,
            original_path: None,
            info: None,
            index_record: None,
            content_record: None,
            evidence: Evidence::default(),
            deleted: false,
            note,
        }
    }
}

#[derive(Default)]
struct Pair<'a> {
    index: Vec<(&'a Entry, IndexInfo)>,
    content: Vec<&'a Entry>,
}

fn read_index(volume: &Volume, catalog: &Catalog, number: u64) -> Option<IndexInfo> {
    let data = catalog.data(volume, number).ok()??;
    if data.size() > MAX_INDEX {
        return None;
    }
    let mut bytes = Vec::new();
    volume.copy_data(&data, &mut bytes).ok()?;
    index_file::parse(&bytes).ok()
}

/// Một $I đọc được: nó nằm ở đâu và trỏ tới $R tên gì.
struct Bin {
    /// Thư mục chứa $I, từ gốc volume (`$Recycle.Bin`, SID).
    folder: Vec<String>,
    /// Phần tên sau `$I`.
    suffix: String,
    info: IndexInfo,
    index_record: u64,
}

/// Thư mục `$R` (hoặc thư mục con) mà MFT record đã bị dùng lại thì không còn là cha
/// của file nào trong catalog. Quét file đã xoá vẫn dựng lại được tên nó từ index và
/// nhật ký: nhận những file đó theo đường dẫn.
fn attach(items: &mut Vec<Item>, bins: &[Bin], files: Vec<DeletedFile>) {
    let key = |folder: &[&str], name: &str| format!("{}\\{name}", folder.join("\\")).to_lowercase();
    let wanted: HashMap<String, &Bin> = bins
        .iter()
        .map(|b| {
            let folder: Vec<&str> = b.folder.iter().map(String::as_str).collect();
            (key(&folder, &format!("$R{}", b.suffix)), b)
        })
        .collect();
    let mut records: HashSet<u64> = items.iter().filter_map(|i| i.content_record).collect();
    let mut found: HashSet<u64> = HashSet::new();
    let mut added = Vec::new();
    for file in files {
        let parts: Vec<&str> = file.path.split('\\').collect();
        let [bin, sid, root, rest @ ..] = parts.as_slice() else {
            continue;
        };
        let Some(b) = wanted.get(&key(&[bin, sid], root)) else {
            continue;
        };
        if file.content_record.is_some_and(|r| !records.insert(r)) {
            continue;
        }
        let mut item = Item::new(
            file.status,
            "thư mục $R không còn nguyên; file tìm lại theo tên thư mục đã dựng lại",
        );
        let mut path = b.info.path.clone();
        for part in rest {
            path.push('\\');
            path.push_str(part);
        }
        item.evidence = file.evidence;
        item.evidence.path = PathState::Full;
        // Chính $R (không phải file bên trong) thì kích thước phải khớp $I.
        if rest.is_empty() && file.size.is_some_and(|s| s != b.info.size) {
            item.status = Status::Unverified;
            item.note = "kích thước $R không khớp $I";
            item.evidence.may_complete = false;
        }
        item.original_path = Some(path);
        item.info = Some(b.info.clone());
        item.index_record = Some(b.index_record);
        item.content_record = file.content_record;
        item.deleted = true;
        found.insert(b.index_record);
        added.push(item);
    }
    // Bỏ mục "không còn $R" của những $I vừa tìm được nội dung.
    items.retain(|i| {
        i.content_record.is_some()
            || i.status != Status::MetadataOnly
            || i.index_record.is_none_or(|r| !found.contains(&r))
    });
    items.append(&mut added);
}

pub fn scan(volume: &Volume, catalog: &Catalog, bitmap: &Bitmap) -> Vec<Item> {
    // Khoá ghép: cùng thư mục cha (kể cả sequence) và cùng phần tên sau $I/$R.
    let mut pairs: BTreeMap<(u64, String), Pair> = BTreeMap::new();
    let mut children: HashMap<u64, Vec<&Entry>> = HashMap::new();
    let mut items = Vec::new();

    let mut numbers: Vec<&u64> = catalog.entries.keys().collect();
    numbers.sort();
    for entry in numbers.iter().filter_map(|n| catalog.entries.get(n)) {
        let Some(file_name) = &entry.name else {
            // Record mất tên: vẫn có thể nhận ra $I resident theo nội dung.
            if !entry.in_use && !entry.is_directory {
                if let Some(info) = read_index(volume, catalog, entry.number) {
                    let mut item = Item::new(
                        Status::MetadataOnly,
                        "$I mất tên, nhận diện theo nội dung; không ghép được $R",
                    );
                    item.original_path = Some(info.path.clone());
                    item.info = Some(info);
                    item.index_record = Some(entry.number);
                    item.deleted = true;
                    items.push(item);
                }
            }
            continue;
        };
        children
            .entry(record_number(file_name.parent))
            .or_default()
            .push(entry);

        let name = &file_name.name;
        let (Some(prefix), Some(suffix)) = (name.get(..2), name.get(2..)) else {
            continue;
        };
        let is_index = prefix.eq_ignore_ascii_case("$I");
        if !is_index && !prefix.eq_ignore_ascii_case("$R") {
            continue;
        }
        let in_bin = catalog.path(entry).is_some_and(|p| {
            p.len() >= 2
                && p.first()
                    .is_some_and(|d| d.eq_ignore_ascii_case("$Recycle.Bin"))
        });
        if !in_bin {
            continue;
        }
        let key = (file_name.parent, suffix.to_lowercase());
        if is_index {
            // $I30 và các tên khác không parse được sẽ bị bỏ qua.
            if let Some(info) = read_index(volume, catalog, entry.number) {
                pairs.entry(key).or_default().index.push((entry, info));
            }
        } else {
            pairs.entry(key).or_default().content.push(entry);
        }
    }

    let mut bins = Vec::new();
    for ((_, suffix), pair) in pairs {
        for (i, info) in &pair.index {
            if let Some(mut folder) = catalog.path(i) {
                folder.pop();
                bins.push(Bin {
                    folder,
                    suffix: suffix.clone(),
                    info: info.clone(),
                    index_record: i.number,
                });
            }
        }
        match (pair.index.as_slice(), pair.content.as_slice()) {
            ([(i, info)], [r]) => {
                if r.is_directory {
                    expand(volume, catalog, bitmap, &children, i, info, r, &mut items);
                } else {
                    let mut item = assess(volume, catalog, bitmap, r);
                    if item.data_size.is_some_and(|s| s != info.size) {
                        item.item.status = Status::Unverified;
                        item.item.note = "kích thước $R không khớp $I";
                        item.item.evidence.may_complete = false;
                    }
                    let mut item = item.item;
                    if !i.in_use {
                        item.deleted = true;
                        if r.in_use {
                            item.note = "$I lấy từ record đã xóa";
                        }
                    }
                    item.original_path = Some(info.path.clone());
                    item.evidence.path = PathState::Full;
                    item.info = Some(info.clone());
                    item.index_record = Some(i.number);
                    items.push(item);
                }
            }
            // Thiếu một phía, hoặc hậu tố trùng nhiều lần: không đoán.
            (indexes, contents) => {
                for (i, info) in indexes {
                    let note = if contents.is_empty() {
                        "không còn $R"
                    } else {
                        "nhiều ứng viên cùng hậu tố, không ghép"
                    };
                    let mut item = Item::new(Status::MetadataOnly, note);
                    item.original_path = Some(info.path.clone());
                    item.evidence.metadata = Metadata::NameOnly;
                    item.evidence.path = PathState::Full;
                    item.info = Some(info.clone());
                    item.index_record = Some(i.number);
                    item.deleted = !i.in_use;
                    items.push(item);
                }
                for r in contents.iter().filter(|r| !r.is_directory) {
                    let mut item = assess(volume, catalog, bitmap, r).item;
                    if item.status != Status::MetadataOnly {
                        item.status = Status::ContentOnly;
                        item.note = if item.evidence.mapping == Mapping::Missing {
                            "không có $I tương ứng; thiếu data run"
                        } else {
                            "không có $I tương ứng"
                        };
                    }
                    items.push(item);
                }
            }
        }
    }
    if !bins.is_empty() {
        let files = fz_metadata_recovery::scan(volume, catalog, bitmap);
        attach(&mut items, &bins, files);
    }
    items
}

struct Assessed {
    item: Item,
    data_size: Option<u64>,
}

fn assess(volume: &Volume, catalog: &Catalog, bitmap: &Bitmap, entry: &Entry) -> Assessed {
    let a = fz_metadata_recovery::assess(volume, catalog, bitmap, entry);
    let mut item = Item::new(a.status, a.note);
    item.content_record = Some(entry.number);
    item.evidence = a.evidence;
    item.deleted = !entry.in_use;
    Assessed {
        item,
        data_size: a.size,
    }
}

/// $R là thư mục: liệt kê mọi file bên trong, giữ đường dẫn tương đối.
#[allow(clippy::too_many_arguments)]
fn expand(
    volume: &Volume,
    catalog: &Catalog,
    bitmap: &Bitmap,
    children: &HashMap<u64, Vec<&Entry>>,
    index: &Entry,
    info: &IndexInfo,
    root: &Entry,
    items: &mut Vec<Item>,
) {
    let mut stack = vec![(root, info.path.clone())];
    let mut seen = std::collections::HashSet::new();
    while let Some((dir, path)) = stack.pop() {
        if !seen.insert(dir.number) {
            continue;
        }
        for child in children.get(&dir.number).into_iter().flatten() {
            let Some(name) = &child.name else { continue };
            // Sequence phải khớp đúng thư mục này.
            if catalog.parent(name.parent).map(|p| p.number) != Some(dir.number) {
                continue;
            }
            let child_path = format!("{path}\\{}", name.name);
            if child.is_directory {
                stack.push((child, child_path));
            } else {
                let mut item = assess(volume, catalog, bitmap, child).item;
                item.original_path = Some(child_path);
                item.evidence.path = PathState::Full;
                item.info = Some(info.clone());
                item.index_record = Some(index.number);
                items.push(item);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, record: u64) -> DeletedFile {
        DeletedFile {
            status: Status::Unverified,
            path: path.into(),
            path_complete: true,
            size: Some(10),
            content_record: Some(record),
            evidence: Evidence::default(),
            deleted_at: None,
            note: "",
        }
    }

    #[test]
    fn files_of_a_rebuilt_r_folder_get_their_original_path() {
        let info = IndexInfo {
            path: "C:\\Dự án".into(),
            version: 2,
            size: 20,
            deleted: 0,
        };
        let bins = [Bin {
            folder: vec!["$Recycle.Bin".into(), "S-1".into()],
            suffix: "abc123".into(),
            info,
            index_record: 50,
        }];
        let mut placeholder = Item::new(Status::MetadataOnly, "không còn $R");
        placeholder.index_record = Some(50);
        let mut items = vec![placeholder];
        attach(
            &mut items,
            &bins,
            vec![
                file("$Recycle.Bin\\S-1\\$RABC123\\con\\a.txt", 60),
                file("$Recycle.Bin\\S-2\\$RABC123\\b.txt", 61),
                file("Users\\c.txt", 62),
            ],
        );
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].original_path.as_deref(),
            Some("C:\\Dự án\\con\\a.txt")
        );
        assert_eq!(items[0].content_record, Some(60));
    }
}
