//! Ghép file chỉ còn tên (từ INDX) với nội dung carve được, theo kích thước và loại.
//!
//! Chỉ ghép khi hai phía đều duy nhất: đúng một tên mất dữ liệu có (kích thước, đuôi)
//! đó, và đúng một ứng viên có (độ dài, đuôi) đó. Kết quả luôn là `Unverified`.

use std::collections::HashMap;

use fz_carving::{Content, Options, Validation};
use fz_core::Status;
use fz_ntfs::volume::Data;
use fz_storage::StorageReader;

use crate::remnant::{Geometry, RemnantFs};

pub const NOTE: &str =
    "nội dung tìm theo kích thước và loại file, không còn metadata xác nhận: hãy mở kiểm tra";

type Key = (u64, &'static str);

/// Đuôi file mà bộ carve có thể nhận ra.
fn kind(path: &str) -> Option<&'static str> {
    let (_, extension) = path.rsplit_once('.')?;
    let extension = extension.to_ascii_lowercase();
    if extension == "jpeg" {
        return Some("jpg");
    }
    [
        "jpg", "png", "pdf", "zip", "docx", "xlsx", "pptx", "mp4", "mov",
    ]
    .into_iter()
    .find(|k| *k == extension)
}

/// Các khoảng byte đã thuộc về file còn metadata; không tìm nội dung ở đó.
fn claimed(filesystems: &[RemnantFs]) -> Vec<(u64, u64)> {
    let mut ranges = Vec::new();
    for fs in filesystems {
        let Some(Geometry {
            start,
            cluster_size,
            ..
        }) = fs.geometry
        else {
            continue;
        };
        let cluster = u64::from(cluster_size);
        let at = |c: u64| c.saturating_mul(cluster).saturating_add(start);
        for file in &fs.files {
            if let Some(Data::Mapped { runs, .. }) = &file.data {
                ranges.extend(runs.iter().filter_map(|r| {
                    let lcn = r.lcn?;
                    Some((at(lcn), at(lcn.saturating_add(r.clusters))))
                }));
            }
        }
    }
    ranges.sort_unstable();
    let mut merged: Vec<(u64, u64)> = Vec::new();
    for (from, to) in ranges {
        match merged.last_mut() {
            Some(last) if from <= last.1 => last.1 = last.1.max(to),
            _ => merged.push((from, to)),
        }
    }
    merged
}

/// Trả về số file được gắn thêm nội dung. Quét lại nguồn một lượt, và chỉ khi có
/// file mất dữ liệu thuộc loại nhận ra được.
pub fn match_names(source: &dyn StorageReader, filesystems: &mut [RemnantFs]) -> usize {
    let mut wanted: HashMap<Key, u32> = HashMap::new();
    for file in filesystems.iter().flat_map(|f| &f.files) {
        if let (None, Some(size), Some(kind)) = (&file.data, file.size, kind(&file.path)) {
            if size > 0 {
                let count = wanted.entry((size, kind)).or_default();
                *count = count.saturating_add(1);
            }
        }
    }
    wanted.retain(|_, names| *names == 1);
    if wanted.is_empty() {
        return 0;
    }
    let options = Options {
        cluster: filesystems
            .iter()
            .find_map(|f| f.geometry)
            .map_or(4096, |g| u64::from(g.cluster_size)),
        origin: filesystems
            .iter()
            .find_map(|f| f.geometry)
            .map_or(0, |g| g.start),
        skip: claimed(filesystems),
    };
    // `None`: có hơn một ứng viên, không chọn.
    let mut candidates: HashMap<Key, Option<Content>> = HashMap::new();
    fz_carving::carve(source, &options, &mut |found| {
        if found.validation == Validation::Weak {
            return;
        }
        let key = (found.content.len(), found.extension);
        if wanted.contains_key(&key) {
            candidates
                .entry(key)
                .and_modify(|c| *c = None)
                .or_insert(Some(found.content));
        }
    });
    let mut matched = 0usize;
    for file in filesystems.iter_mut().flat_map(|f| &mut f.files) {
        if file.data.is_some() {
            continue;
        }
        let Some(key) = file.size.zip(kind(&file.path)) else {
            continue;
        };
        if let Some(content) = candidates.remove(&key).flatten() {
            file.carved = Some(content);
            file.status = Status::Unverified;
            file.note = NOTE;
            // Ghép theo phỏng đoán: checksum đúng không chứng minh đúng file.
            file.evidence.may_complete = false;
            matched = matched.saturating_add(1);
        }
    }
    matched
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remnant::RemnantFile;

    const PDF: &[u8] = b"%PDF-1.4\n1 0 obj\n<< >>\nendobj\nxref\n0 1\n0000000000 65535 f \n\
trailer\n<< /Size 1 >>\nstartxref\n30\n%%EOF\n";

    struct Memory(Vec<u8>);
    impl StorageReader for Memory {
        fn len(&self) -> u64 {
            self.0.len() as u64
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> fz_core::Result<usize> {
            let data = usize::try_from(offset)
                .ok()
                .and_then(|at| self.0.get(at..))
                .unwrap_or(&[]);
            let n = data.len().min(buf.len());
            if let (Some(to), Some(from)) = (buf.get_mut(..n), data.get(..n)) {
                to.copy_from_slice(from);
            }
            Ok(n)
        }
    }

    fn disk(copies: usize) -> Memory {
        let mut bytes = Vec::new();
        for _ in 0..copies {
            let mut cluster = PDF.to_vec();
            cluster.resize(4096, 0);
            bytes.extend(cluster);
        }
        bytes.resize(64 * 1024, 0);
        Memory(bytes)
    }

    fn lost(names: &[&str]) -> Vec<RemnantFs> {
        vec![RemnantFs {
            geometry: None,
            record_size: 1024,
            files: names
                .iter()
                .map(|name| RemnantFile {
                    status: Status::MetadataOnly,
                    path: (*name).to_string(),
                    path_complete: true,
                    size: Some(PDF.len() as u64),
                    record: 0,
                    data: None,
                    carved: None,
                    times: None,
                    evidence: Default::default(),
                    note: "",
                })
                .collect(),
        }]
    }

    #[test]
    fn matches_only_when_both_sides_are_unique() {
        let mut one = lost(&["a\\x.PDF"]);
        assert_eq!(match_names(&disk(1), &mut one), 1);
        let file = one.first().and_then(|f| f.files.first());
        assert!(file.is_some_and(|f| f.carved.is_some() && f.status == Status::Unverified));
        // Hai tên cùng kích thước, hoặc hai nội dung cùng kích thước: không chọn.
        assert_eq!(match_names(&disk(1), &mut lost(&["x.pdf", "y.pdf"])), 0);
        assert_eq!(match_names(&disk(2), &mut lost(&["x.pdf"])), 0);
        // Khác loại hoặc không nhận ra được loại.
        assert_eq!(match_names(&disk(1), &mut lost(&["x.jpg"])), 0);
        assert_eq!(match_names(&disk(1), &mut lost(&["x.txt"])), 0);
    }
}
