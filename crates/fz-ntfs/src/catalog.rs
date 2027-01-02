//! Quét toàn bộ MFT (cả record đã xóa) thành danh mục gọn trong RAM.

use std::collections::HashMap;

use fz_core::{u32_at, Error, Result, Times};

use crate::name::{self, record_number, sequence};
use crate::record::{self, Body, ATTR_DATA, ATTR_FILE_NAME};
use crate::volume::{Data, Volume};

const ROOT: u64 = 5;
const BITMAP: u64 = 6;
const MAX_DEPTH: usize = 256;

#[derive(Debug, Clone)]
pub struct Entry {
    pub number: u64,
    pub sequence: u16,
    pub in_use: bool,
    pub is_directory: bool,
    /// `None` khi record không còn $FILE_NAME.
    pub name: Option<name::FileName>,
    pub times: Option<Times>,
}

#[derive(Default)]
pub struct Catalog {
    pub entries: HashMap<u64, Entry>,
    /// base record -> các extension record.
    extensions: HashMap<u64, Vec<u64>>,
    /// $FILE_NAME bị đẩy sang extension record, kèm tham chiếu base (số và sequence).
    extension_names: Vec<(u64, name::FileName)>,
    /// Record có chữ ký FILE nhưng hỏng.
    pub bad_records: u64,
}

impl Catalog {
    pub fn scan(volume: &Volume) -> Catalog {
        let mut catalog = Catalog::default();
        for number in 0..volume.record_count {
            if catalog.add(volume, number).is_err() {
                catalog.bad_records = catalog.bad_records.saturating_add(1);
            }
        }
        catalog.apply_extension_names();
        catalog
    }

    /// Chỉ gán tên cho base record đúng đời: record đã dùng lại cho file khác không
    /// được nhận tên của file cũ.
    fn apply_extension_names(&mut self) {
        for (base, name) in &self.extension_names {
            if let Some(entry) = self.entries.get_mut(&record_number(*base)) {
                if belongs(*base, entry.sequence, entry.in_use) {
                    entry.name.get_or_insert_with(|| name.clone());
                }
            }
        }
    }

    fn add(&mut self, volume: &Volume, number: u64) -> Result<()> {
        let Some(buf) = volume.read_record(number)? else {
            return Ok(());
        };
        let rec = record::parse(&buf)?;
        // Ưu tiên tên dài (Win32/POSIX) hơn tên 8.3.
        let name = rec
            .attributes
            .iter()
            .filter(|a| a.type_code == ATTR_FILE_NAME)
            .filter_map(|a| match a.body {
                Body::Resident(v) => name::parse(v).ok(),
                Body::NonResident { .. } => None,
            })
            .min_by_key(|n| n.namespace == name::NAMESPACE_DOS);
        if rec.base != 0 {
            let base = record_number(rec.base);
            self.extensions.entry(base).or_default().push(number);
            if let Some(name) = name {
                self.extension_names.push((rec.base, name));
            }
            return Ok(());
        }
        self.entries.insert(
            number,
            Entry {
                number,
                sequence: rec.sequence,
                in_use: rec.in_use,
                is_directory: rec.is_directory,
                name,
                times: rec.times(),
            },
        );
        Ok(())
    }

    /// Thư mục mà `reference` trỏ tới, chỉ khi sequence chứng tỏ record chưa bị dùng lại.
    pub fn parent(&self, reference: u64) -> Option<&Entry> {
        let entry = self.entries.get(&record_number(reference))?;
        let wanted = sequence(reference);
        // NTFS tăng sequence khi xóa record.
        let same =
            entry.sequence == wanted || (!entry.in_use && entry.sequence == wanted.wrapping_add(1));
        (same && entry.is_directory).then_some(entry)
    }

    /// Đường dẫn từ gốc volume. `None` nếu chuỗi thư mục cha bị đứt.
    pub fn path(&self, entry: &Entry) -> Option<Vec<String>> {
        let mut parts = Vec::new();
        let mut current = entry;
        while current.number != ROOT {
            if parts.len() >= MAX_DEPTH {
                return None;
            }
            let file_name = current.name.as_ref()?;
            parts.push(file_name.name.clone());
            current = self.parent(file_name.parent)?;
        }
        parts.reverse();
        Some(parts)
    }

    /// $FILE_NAME đã bị gỡ khỏi record nhưng byte còn nằm ở phần dư sau attribute cuối.
    /// Chỉ nhận khi thư mục cha còn đúng sequence và mọi ứng viên cùng một tên.
    pub fn residual_name(&self, volume: &Volume, number: u64) -> Option<name::FileName> {
        let mut found: Option<name::FileName> = None;
        let extensions = self.extensions.get(&number).into_iter().flatten();
        for &n in std::iter::once(&number).chain(extensions) {
            let Some(buf) = volume.read_record(n).ok().flatten() else {
                continue;
            };
            let Ok(rec) = record::parse(&buf) else {
                continue;
            };
            if n != number
                && (record_number(rec.base) != number
                    || !self
                        .entries
                        .get(&number)
                        .is_some_and(|e| belongs(rec.base, e.sequence, e.in_use)))
            {
                continue;
            }
            let used = u32_at(&buf, 0x18).unwrap_or(0) as usize;
            let mut at = used.saturating_sub(8).next_multiple_of(8);
            while let Some(rest) = buf.get(at..).filter(|r| r.len() >= 0x42) {
                at = at.saturating_add(8);
                let Some(candidate) = name::parse_plausible(rest) else {
                    continue;
                };
                let in_root = record_number(candidate.parent) == ROOT;
                if candidate.namespace == name::NAMESPACE_DOS
                    || !(in_root || self.parent(candidate.parent).is_some())
                {
                    continue;
                }
                if found
                    .as_ref()
                    .is_some_and(|f| (f.parent, &f.name) != (candidate.parent, &candidate.name))
                {
                    return None;
                }
                found = Some(candidate);
            }
        }
        found
    }

    /// Stream $DATA không tên.
    pub fn data(&self, volume: &Volume, number: u64) -> Result<Option<Data>> {
        self.stream(volume, number, ATTR_DATA, false)
    }

    /// Gộp một attribute từ base record và các extension record.
    pub fn stream(
        &self,
        volume: &Volume,
        number: u64,
        type_code: u32,
        named: bool,
    ) -> Result<Option<Data>> {
        self.collect(volume, number, |a| {
            a.type_code == type_code && a.named == named
        })
    }

    /// Stream $DATA có tên `name`, ví dụ `$J` của `$UsnJrnl`.
    pub fn named_data(&self, volume: &Volume, number: u64, name: &str) -> Result<Option<Data>> {
        let wanted: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        self.collect(volume, number, |a| {
            a.type_code == ATTR_DATA && a.name == wanted.as_slice()
        })
    }

    fn collect(
        &self,
        volume: &Volume,
        number: u64,
        wanted_attribute: impl Fn(&record::Attribute) -> bool,
    ) -> Result<Option<Data>> {
        let mut records = vec![number];
        records.extend(self.extensions.get(&number).into_iter().flatten());
        let wanted = self.entries.get(&number).map(|e| (e.sequence, e.in_use));
        let mut runs = Vec::new();
        let mut sizes = None;
        let mut unit = 0;
        for n in records {
            let Some(buf) = volume.read_record(n)? else {
                continue;
            };
            let rec = record::parse(&buf)?;
            if n != number {
                // Bỏ extension record thuộc đời trước của base record.
                let ok = wanted.is_some_and(|(seq, in_use)| belongs(rec.base, seq, in_use));
                if !ok {
                    continue;
                }
            }
            for a in &rec.attributes {
                if !wanted_attribute(a) {
                    continue;
                }
                let compression = a.compression(volume.boot.cluster_size)?;
                match a.body {
                    Body::Resident(v) => return Ok(Some(Data::Resident(v.to_vec()))),
                    Body::NonResident {
                        first_vcn,
                        data_size,
                        initialized_size,
                        ..
                    } => {
                        if first_vcn == 0 {
                            sizes = Some((data_size, initialized_size));
                            unit = compression;
                        }
                        runs.extend(a.runs(volume.boot.total_clusters())?);
                    }
                }
            }
        }
        runs.sort_by_key(|r| r.vcn);
        Ok(sizes.map(|(size, initialized)| Data::Mapped {
            runs,
            size,
            initialized,
            unit,
        }))
    }
}

/// Extension record trỏ tới `base` có thuộc record mang `sequence` không. NTFS tăng
/// sequence khi xoá, nên record đã xoá được lệch một.
fn belongs(base: u64, record_sequence: u16, in_use: bool) -> bool {
    let wanted = sequence(base);
    wanted == record_sequence || (!in_use && wanted.wrapping_add(1) == record_sequence)
}

/// $Bitmap hiện tại của volume: bit 1 là cluster đang được cấp phát.
pub struct Bitmap {
    bits: Vec<u8>,
    lost: u64,
}

impl Bitmap {
    pub fn load(volume: &Volume, catalog: &Catalog) -> Result<Self> {
        let data = catalog
            .data(volume, BITMAP)?
            .ok_or(Error::Invalid("không đọc được $Bitmap"))?;
        let needed = volume.boot.total_clusters().div_ceil(8);
        // Chặn cấp phát quá mức khi boot sector hoặc record bị hỏng.
        if data.size() > needed.saturating_add(4096) || data.size() > 1 << 29 {
            return Err(Error::Invalid("kích thước $Bitmap"));
        }
        let mut bytes = Vec::new();
        // Đoạn không đọc được: coi mọi cluster trong đó là đang dùng, để không kết
        // luận "còn trống" từ dữ liệu không có.
        let mut lost = 0u64;
        for (offset, len) in volume.copy_data_lossy(&data, &mut bytes)? {
            lost = lost.saturating_add(len);
            let from = usize::try_from(offset).unwrap_or(usize::MAX);
            let len = usize::try_from(len).unwrap_or(usize::MAX);
            for byte in bytes.iter_mut().skip(from).take(len) {
                *byte = 0xFF;
            }
        }
        Ok(Self { bits: bytes, lost })
    }

    /// Số byte của $Bitmap không đọc được.
    pub fn unreadable(&self) -> u64 {
        self.lost
    }

    pub fn is_set(&self, cluster: u64) -> bool {
        usize::try_from(cluster / 8)
            .ok()
            .and_then(|i| self.bits.get(i))
            // Ngoài phạm vi bitmap: coi là đã dùng, không tự tin quá mức.
            .is_none_or(|b| b >> (cluster % 8) & 1 == 1)
    }

    /// (số cluster đang bị cấp phát, tổng số cluster) của một stream.
    pub fn allocated(&self, data: &Data) -> (u64, u64) {
        let Data::Mapped { runs, .. } = data else {
            return (0, 0);
        };
        let (mut used, mut total) = (0u64, 0u64);
        for run in runs {
            let Some(lcn) = run.lcn else { continue };
            for c in lcn..lcn.saturating_add(run.clusters) {
                total = total.saturating_add(1);
                if self.is_set(c) {
                    used = used.saturating_add(1);
                }
            }
        }
        (used, total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_name_needs_the_same_generation() {
        let mut catalog = Catalog::default();
        for (number, sequence, in_use) in [(40u64, 3u16, true), (41, 3, false), (42, 5, true)] {
            catalog.entries.insert(
                number,
                Entry {
                    number,
                    sequence,
                    in_use,
                    is_directory: false,
                    name: None,
                    times: None,
                },
            );
        }
        for (number, sequence) in [(40u64, 3u64), (41, 2), (42, 4)] {
            let name = name::FileName {
                parent: ROOT,
                namespace: 1,
                name: format!("{number}"),
            };
            catalog
                .extension_names
                .push((number | sequence << 48, name));
        }
        catalog.apply_extension_names();
        let named = |n: u64| catalog.entries.get(&n).is_some_and(|e| e.name.is_some());
        // Đúng đời, và đã xoá (lệch một) thì nhận; record đã dùng lại thì không.
        assert!(named(40) && named(41));
        assert!(!named(42));
    }
}
