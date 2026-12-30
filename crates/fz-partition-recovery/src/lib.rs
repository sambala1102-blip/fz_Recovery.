//! Tìm volume NTFS (kể cả đã bị xóa khỏi bảng phân vùng) bằng cách quét boot sector.
//! Mỗi giả thuyết được giữ riêng; không trộn dữ liệu giữa các phiên bản filesystem.

pub mod content;
pub mod remnant;

use std::collections::BTreeMap;

use fz_core::Result;
use fz_ntfs::boot::BootSector;
use fz_ntfs::record::{self, Body, ATTR_FILE_NAME};
use fz_partition::Partition;
use fz_storage::{read_lossy, StorageReader};

const CHUNK: usize = 1 << 20;
const STEP: usize = 512;
const MAX_HITS: usize = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// $MFT đọc được đúng chỗ boot sector chỉ ra và khớp kích thước volume.
    Confirmed,
    /// Chỉ còn $MFTMirr: $MFT đã bị ghi đè hoặc hỏng, chưa khôi phục được cây thư mục.
    MirrorOnly,
    /// Chỉ có boot sector, không thấy $MFT.
    BootOnly,
}

#[derive(Debug, Clone)]
pub struct Candidate {
    pub start: u64,
    pub boot: BootSector,
    pub primary_boot: bool,
    pub backup_boot: bool,
    pub mft: bool,
    pub mft_mirror: bool,
    pub in_table: bool,
    /// Nằm trọn bên trong một ứng viên khác (file image, hoặc volume cũ).
    pub nested: bool,
}

impl Candidate {
    /// Kích thước gồm cả sector backup.
    pub fn size(&self) -> u64 {
        self.boot
            .backup_offset()
            .saturating_add(u64::from(self.boot.bytes_per_sector))
    }

    pub fn level(&self) -> Level {
        if self.mft {
            Level::Confirmed
        } else if self.mft_mirror {
            Level::MirrorOnly
        } else {
            Level::BootOnly
        }
    }

    /// Nơi nên đọc boot sector.
    pub fn boot_at(&self) -> Option<u64> {
        if self.primary_boot {
            Some(self.start)
        } else if self.backup_boot {
            self.start.checked_add(self.boot.backup_offset())
        } else {
            None
        }
    }

    pub fn evidence(&self) -> String {
        let flags = [
            (self.primary_boot, "boot"),
            (self.backup_boot, "backup-boot"),
            (self.mft, "MFT"),
            (self.mft_mirror, "MFTMirr"),
            (self.in_table, "có-trong-bảng"),
            (self.nested, "lồng-trong-ứng-viên-khác"),
        ];
        let names: Vec<&str> = flags.iter().filter(|f| f.0).map(|f| f.1).collect();
        names.join(",")
    }
}

pub struct Report {
    pub table: Vec<Partition>,
    pub candidates: Vec<Candidate>,
    /// Số byte không đọc được khi quét.
    pub unreadable: u64,
}

/// Record 0 tại `lcn` có đúng là $MFT không.
fn is_mft(source: &dyn StorageReader, start: u64, boot: &BootSector, lcn: u64) -> bool {
    let Some(at) = lcn
        .checked_mul(u64::from(boot.cluster_size))
        .and_then(|o| o.checked_add(start))
    else {
        return false;
    };
    let mut buf = vec![0u8; boot.record_size as usize];
    if source.read_exact_at(at, &mut buf).is_err() || record::apply_fixup(&mut buf).is_err() {
        return false;
    }
    let Ok(rec) = record::parse(&buf) else {
        return false;
    };
    rec.attributes.iter().any(|a| {
        a.type_code == ATTR_FILE_NAME
            && matches!(a.body, Body::Resident(v)
                if fz_ntfs::name::parse(v).is_ok_and(|n| n.name == "$MFT"))
    })
}

type Key = (u64, u64, u64, u64);

fn consider(
    source: &dyn StorageReader,
    found: &mut BTreeMap<Key, Candidate>,
    start: u64,
    boot: &BootSector,
    is_backup: bool,
) {
    let key = (start, boot.serial, boot.total_sectors, boot.mft_lcn);
    let candidate = found.entry(key).or_insert_with(|| Candidate {
        start,
        boot: boot.clone(),
        primary_boot: false,
        backup_boot: false,
        mft: is_mft(source, start, boot, boot.mft_lcn)
            && fz_ntfs::volume::mft_belongs(source, start, boot) != Some(false),
        mft_mirror: is_mft(source, start, boot, boot.mft_mirror_lcn),
        in_table: false,
        nested: false,
    });
    if is_backup {
        candidate.backup_boot = true;
    } else {
        candidate.primary_boot = true;
    }
}

/// Quét toàn bộ nguồn. `progress(đã quét, tổng)` được gọi sau mỗi khối.
pub fn scan(source: &dyn StorageReader, progress: &mut dyn FnMut(u64, u64)) -> Result<Report> {
    scan_with(source, progress, &mut |_| {})
}

/// Như `scan`, đồng thời đưa từng khối `CHUNK` đã đọc cho `visit`, theo đúng thứ tự.
fn scan_with(
    source: &dyn StorageReader,
    progress: &mut dyn FnMut(u64, u64),
    visit: &mut dyn FnMut(&[u8]),
) -> Result<Report> {
    let table = fz_partition::read_table(source);
    let total = source.len();
    let mut found = BTreeMap::new();
    let mut buf = vec![0u8; CHUNK];
    let mut offset = 0u64;
    let mut hits = 0usize;
    let mut unreadable = 0u64;
    while offset < total {
        let len = usize::try_from(total.saturating_sub(offset))
            .unwrap_or(CHUNK)
            .min(CHUNK);
        let Some(chunk) = buf.get_mut(..len) else {
            break;
        };
        // Sector lỗi được điền 0 và đếm lại, không dừng cả lần quét.
        unreadable = unreadable.saturating_add(read_lossy(source, offset, chunk));
        visit(chunk);
        {
            for (i, s) in chunk.as_chunks::<STEP>().0.iter().enumerate() {
                if s.get(3..11) != Some(b"NTFS    ".as_slice()) || hits >= MAX_HITS {
                    continue;
                }
                let Ok(boot) = BootSector::parse(s) else {
                    continue;
                };
                hits = hits.saturating_add(1);
                let at = offset.saturating_add((i as u64).saturating_mul(STEP as u64));
                // Sector này có thể là bản chính hoặc bản backup.
                consider(source, &mut found, at, &boot, false);
                if let Some(start) = at.checked_sub(boot.backup_offset()) {
                    consider(source, &mut found, start, &boot, true);
                }
            }
        }
        offset = offset.saturating_add(len as u64);
        progress(offset, total);
    }

    let mut candidates: Vec<Candidate> = found.into_values().collect();
    // Loại giả thuyết sai: không thấy MFT, trong khi cùng boot sector đó đã được xác nhận
    // ở vị trí khác.
    let confirmed: Vec<(u64, u64)> = candidates
        .iter()
        .filter(|c| c.level() != Level::BootOnly)
        .map(|c| (c.boot.serial, c.boot.total_sectors))
        .collect();
    candidates.retain(|c| {
        c.level() != Level::BootOnly || !confirmed.contains(&(c.boot.serial, c.boot.total_sectors))
    });
    // Không có MFT và chỉ suy ra từ "backup" thì sector đó được coi là bản chính.
    candidates.retain(|c| c.level() != Level::BootOnly || c.primary_boot);

    let spans: Vec<(u64, u64)> = candidates
        .iter()
        .filter(|c| c.level() != Level::BootOnly)
        .map(|c| (c.start, c.start.saturating_add(c.size())))
        .collect();
    for c in &mut candidates {
        c.in_table = table.iter().any(|p| p.start == c.start);
        let end = c.start.saturating_add(c.size());
        c.nested = spans
            .iter()
            .any(|&(s, e)| s <= c.start && end <= e && (s, e) != (c.start, end));
    }
    candidates.sort_by_key(|c| (c.level(), c.start));
    Ok(Report {
        table,
        candidates,
        unreadable,
    })
}
