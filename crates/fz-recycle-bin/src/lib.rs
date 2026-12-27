//! Tìm và ghép $I/$R, cả record đã xóa.

pub mod index_file;

use std::collections::{BTreeMap, HashMap};

use fz_core::Status;
use fz_ntfs::catalog::{Bitmap, Catalog, Entry};
use fz_ntfs::name::record_number;
use fz_ntfs::volume::{Data, Volume};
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

    for pair in pairs.into_values() {
        match (pair.index.as_slice(), pair.content.as_slice()) {
            ([(i, info)], [r]) => {
                if r.is_directory {
                    expand(volume, catalog, bitmap, &children, i, info, r, &mut items);
                } else {
                    let mut item = assess(volume, catalog, bitmap, r);
                    if item.data_size.is_some_and(|s| s != info.size) {
                        item.item.status = Status::Unverified;
                        item.item.note = "kích thước $R không khớp $I";
                    }
                    let mut item = item.item;
                    if !i.in_use {
                        item.deleted = true;
                        if r.in_use {
                            item.note = "$I lấy từ record đã xóa";
                        }
                    }
                    item.original_path = Some(info.path.clone());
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
                    item.info = Some(info.clone());
                    item.index_record = Some(i.number);
                    item.deleted = !i.in_use;
                    items.push(item);
                }
                for r in contents.iter().filter(|r| !r.is_directory) {
                    let mut item = assess(volume, catalog, bitmap, r).item;
                    if matches!(item.status, Status::Complete | Status::Unverified) {
                        item.status = Status::ContentOnly;
                        item.note = "không có $I tương ứng";
                    }
                    items.push(item);
                }
            }
        }
    }
    items
}

struct Assessed {
    item: Item,
    data_size: Option<u64>,
}

/// Đánh giá khả năng đọc lại nội dung của một record.
fn assess(volume: &Volume, catalog: &Catalog, bitmap: &Bitmap, entry: &Entry) -> Assessed {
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
    let mut item = Item::new(status, note);
    item.content_record = Some(entry.number);
    item.deleted = !entry.in_use;
    Assessed {
        data_size: data.map(|d| d.size()),
        item,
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
                item.info = Some(info.clone());
                item.index_record = Some(index.number);
                items.push(item);
            }
        }
    }
}
