//! Sau format: gom FILE record và INDX còn sót nằm ngoài $MFT hiện tại, dựng lại cây thư mục.
//!
//! Các record được nhóm theo vị trí gốc của $MFT chứa chúng. Hai nhóm chỉ được gộp khi cùng
//! hình học đã kiểm chứng và không trùng số record.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use fz_core::{
    u16_at, u32_at, Allocation, Evidence, Mapping, Metadata, PathState, Result, Status, Times,
};
use fz_ntfs::boot::BootSector;
use fz_ntfs::catalog::{Bitmap, Catalog};
use fz_ntfs::index;
use fz_ntfs::name::{self, record_number, sequence, FileName, NAMESPACE_DOS};
use fz_ntfs::record::{self, Body, ATTR_DATA, ATTR_FILE_NAME, ATTR_INDEX_ALLOCATION};
use fz_ntfs::runs::{self, Run};
use fz_ntfs::volume::{Data, Volume};
use fz_storage::{read_lossy, StorageReader};

use crate::{Candidate, Level};

const CHUNK: usize = 1 << 20;
const STEP: usize = 512;
const ROOT: u64 = 5;
const FIRST_USER_RECORD: u64 = 24;
const MAX_RECORDS: usize = 4_000_000;
const MAX_DEPTH: usize = 256;
const PROBES: usize = 64;
const CLUSTERS: [u32; 8] = [4096, 512, 1024, 2048, 8192, 16384, 32768, 65536];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    pub start: u64,
    pub cluster_size: u32,
    /// Có thư mục cũ mà data run dẫn đúng tới INDX của chính nó.
    pub verified: bool,
}

#[derive(Debug)]
pub struct RemnantFile {
    pub status: Status,
    pub path: String,
    pub path_complete: bool,
    pub size: Option<u64>,
    pub record: u64,
    pub data: Option<Data>,
    /// Nội dung ghép theo kích thước và loại khi record đã mất (xem `content`).
    pub carved: Option<fz_carving::Content>,
    pub times: Option<Times>,
    pub evidence: Evidence,
    pub note: &'static str,
}

#[derive(Debug)]
pub struct RemnantFs {
    pub geometry: Option<Geometry>,
    pub record_size: u32,
    pub files: Vec<RemnantFile>,
}

impl RemnantFs {
    /// Volume ảo để đọc dữ liệu. Không có hình học thì chỉ đọc được dữ liệu resident.
    pub fn volume<'a>(&self, source: &'a dyn StorageReader) -> Option<Volume<'a>> {
        let (start, cluster) = self
            .geometry
            .map_or((0, 4096), |g| (g.start, g.cluster_size));
        Some(Volume::without_mft(
            source,
            start,
            virtual_boot(source, start, cluster, self.record_size)?,
        ))
    }
}

pub struct RemnantReport {
    /// Số byte không đọc được khi quét.
    pub unreadable: u64,
    /// Số cấu trúc FILE chưa được xét vì vượt trần: kết quả không đầy đủ.
    pub skipped_records: u64,
    /// Offset các volume còn mở được bình thường; record của chúng không nằm trong kết quả.
    pub current_volumes: Vec<u64>,
    pub filesystems: Vec<RemnantFs>,
}

fn virtual_boot(
    source: &dyn StorageReader,
    start: u64,
    cluster_size: u32,
    record_size: u32,
) -> Option<BootSector> {
    Some(BootSector {
        bytes_per_sector: 512,
        cluster_size,
        total_sectors: source.len().checked_sub(start)? / 512,
        mft_lcn: 0,
        mft_mirror_lcn: 0,
        record_size,
        index_record_size: 4096,
        serial: 0,
    })
}

fn total_clusters(source: &dyn StorageReader, start: u64, cluster: u32) -> u64 {
    source
        .len()
        .saturating_sub(start)
        .checked_div(u64::from(cluster))
        .unwrap_or(0)
}

enum RawData {
    Resident(Vec<u8>),
    Mapped {
        first_vcn: u64,
        size: u64,
        initialized: u64,
        unit: u32,
        mapping: Vec<u8>,
    },
}

struct Raw {
    sequence: u16,
    in_use: bool,
    is_directory: bool,
    base: u64,
    name: Option<FileName>,
    data: Vec<RawData>,
    index: Option<Vec<u8>>,
    unsupported: bool,
    times: Option<Times>,
}

fn raw_record(buf: &[u8]) -> Result<Raw> {
    let rec = record::parse(buf)?;
    let mut raw = Raw {
        sequence: rec.sequence,
        in_use: rec.in_use,
        is_directory: rec.is_directory,
        base: rec.base,
        name: None,
        data: Vec::new(),
        index: None,
        unsupported: false,
        times: rec.times(),
    };
    for a in &rec.attributes {
        match (a.type_code, a.named, &a.body) {
            (ATTR_FILE_NAME, _, Body::Resident(v)) => {
                if let Ok(n) = name::parse(v) {
                    if raw.name.is_none() || n.namespace != NAMESPACE_DOS {
                        raw.name = Some(n);
                    }
                }
            }
            (ATTR_DATA, false, _) if a.compression(4096).is_err() => raw.unsupported = true,
            (ATTR_DATA, false, Body::Resident(v)) => raw.data.push(RawData::Resident(v.to_vec())),
            (
                ATTR_DATA,
                false,
                Body::NonResident {
                    first_vcn,
                    data_size,
                    initialized_size,
                    mapping,
                    ..
                },
            ) => raw.data.push(RawData::Mapped {
                first_vcn: *first_vcn,
                size: *data_size,
                initialized: *initialized_size,
                unit: a.compression(4096).unwrap_or(0),
                mapping: mapping.to_vec(),
            }),
            (ATTR_INDEX_ALLOCATION, _, Body::NonResident { mapping, .. }) => {
                raw.index = Some(mapping.to_vec());
            }
            _ => {}
        }
    }
    Ok(raw)
}

/// Volume còn đang mở được: phải loại record của nó ra và biết nó đang dùng cluster nào.
struct Current {
    start: u64,
    end: u64,
    cluster: u64,
    mft: Vec<(u64, u64)>,
    bitmap: Option<Bitmap>,
    names: HashSet<(u64, u64, String)>,
}

fn current_volumes(source: &dyn StorageReader, candidates: &[Candidate]) -> Vec<Current> {
    let mut found = Vec::new();
    for c in candidates.iter().filter(|c| c.level() == Level::Confirmed) {
        let Some(at) = c.boot_at() else { continue };
        let mut sector = [0u8; 512];
        if source.read_exact_at(at, &mut sector).is_err() {
            continue;
        }
        let Ok(volume) =
            BootSector::parse(&sector).and_then(|boot| Volume::open_with(source, c.start, boot))
        else {
            continue;
        };
        let catalog = Catalog::scan(&volume);
        let names = catalog
            .entries
            .values()
            .filter_map(|e| {
                let n = e.name.as_ref()?;
                Some((e.number, record_number(n.parent), n.name.clone()))
            })
            .collect();
        found.push(Current {
            start: c.start,
            end: c.start.saturating_add(c.size()),
            cluster: u64::from(volume.boot.cluster_size),
            mft: volume.mft_extents(),
            bitmap: Bitmap::load(&volume, &catalog).ok(),
            names,
        });
    }
    found
}

/// Byte `[at, at + len)` có đang được volume hiện tại nào cấp phát không.
fn in_use_now(current: &[Current], at: u64, len: u64) -> bool {
    current.iter().any(|v| {
        let from = at.max(v.start);
        let to = at.saturating_add(len).min(v.end);
        let (Some(bitmap), true) = (&v.bitmap, from < to) else {
            return false;
        };
        let first = from.saturating_sub(v.start).checked_div(v.cluster);
        let last = to
            .saturating_sub(v.start)
            .saturating_sub(1)
            .checked_div(v.cluster);
        match (first, last) {
            (Some(a), Some(b)) => (a..=b).any(|c| bitmap.is_set(c)),
            _ => false,
        }
    })
}

/// Khoá nhóm: (vị trí của record số 0, kích thước record).
type Group = BTreeMap<u64, Raw>;
/// Tên lấy từ INDX theo tham chiếu (record + sequence). `None` là mâu thuẫn.
type Names = HashMap<u64, Option<(u64, String)>>;

struct Scan {
    /// Số cấu trúc FILE bị bỏ vì đã chạm trần `MAX_RECORDS`.
    skipped: u64,
    groups: BTreeMap<(u64, u32), Group>,
    names: Names,
    /// Tham chiếu -> kích thước của các file (không phải thư mục) thấy trong INDX.
    listed: BTreeMap<u64, u64>,
}

/// Khối này có sector nào mở đầu bằng cấu trúc mà `sweep` quan tâm không.
fn has_structures(chunk: &[u8]) -> bool {
    chunk
        .as_chunks::<STEP>()
        .0
        .iter()
        .any(|s| s.starts_with(b"FILE") || s.starts_with(b"INDX"))
}

/// Cấu trúc tại sector `index` của khối, lấy ngay trong khối đã đọc khi nằm trọn
/// trong đó; vắt qua ranh giới khối thì đọc lại từ nguồn.
fn structure_in(source: &dyn StorageReader, part: &[u8], index: usize, at: u64) -> Option<Vec<u8>> {
    let from = index.checked_mul(STEP)?;
    let header = part.get(from..)?;
    let count = usize::from(u16_at(header, 6).ok()?);
    let len = count.checked_sub(1)?.checked_mul(STEP)?;
    if !(1024..=65536).contains(&len) || !len.is_power_of_two() {
        return None;
    }
    match header.get(..len) {
        Some(bytes) => Some(bytes.to_vec()),
        None => {
            let mut buf = vec![0u8; len];
            source.read_exact_at(at, &mut buf).ok()?;
            Some(buf)
        }
    }
}

/// `wanted[i]`: khối thứ i có cấu trúc cần xem (ghi lại ở lượt đọc đầu). Khối khác
/// không phải đọc lại.
fn sweep(
    source: &dyn StorageReader,
    current: &[Current],
    wanted: &[bool],
    limit: usize,
    progress: &mut dyn FnMut(u64, u64),
) -> Scan {
    let mut scan = Scan {
        groups: BTreeMap::new(),
        names: HashMap::new(),
        listed: BTreeMap::new(),
        skipped: 0,
    };
    let total = source.len();
    let mut chunk = vec![0u8; CHUNK];
    let mut offset = 0u64;
    let mut records = 0usize;
    let mut wanted = wanted.iter();
    while offset < total {
        let len = usize::try_from(total.saturating_sub(offset))
            .unwrap_or(CHUNK)
            .min(CHUNK);
        let Some(part) = chunk.get_mut(..len) else {
            break;
        };
        if !wanted.next().copied().unwrap_or(true) {
            offset = offset.saturating_add(len as u64);
            progress(offset, total);
            continue;
        }
        // Số byte hỏng đã được đếm ở lượt quét phân vùng. Khối có sector hỏng thì
        // đọc lại từng cấu trúc, để không nhận cấu trúc có phần bị điền 0.
        let damaged = read_lossy(source, offset, part) > 0;
        {
            for (i, s) in part.as_chunks::<STEP>().0.iter().enumerate() {
                let is_file = s.starts_with(b"FILE");
                if !is_file && !s.starts_with(b"INDX") {
                    continue;
                }
                let at = offset.saturating_add((i.saturating_mul(STEP)) as u64);
                // Khối hỏng: chỉ đưa phần đầu vào, buộc đọc lại từ nguồn.
                let found = if damaged {
                    structure_in(source, s, 0, at)
                } else {
                    structure_in(source, part, i, at)
                };
                let Some(mut buf) = found else {
                    continue;
                };
                if !is_file {
                    add_names(&mut scan, current, &mut buf);
                    continue;
                }
                let inside_current = current
                    .iter()
                    .any(|v| v.mft.iter().any(|&(a, b)| (a..b).contains(&at)));
                if inside_current {
                    continue;
                }
                if records >= limit {
                    scan.skipped = scan.skipped.saturating_add(1);
                    continue;
                }
                // Số record chỉ được ghi từ NTFS 3.1 (USA bắt đầu từ 0x30).
                if u16_at(&buf, 4).map_or(true, |usa| usa < 0x30)
                    || record::apply_fixup(&mut buf).is_err()
                {
                    continue;
                }
                let (Ok(number), Ok(raw)) = (u32_at(&buf, 0x2C), raw_record(&buf)) else {
                    continue;
                };
                let number = u64::from(number);
                let size = buf.len() as u64;
                let Some(base) = number.checked_mul(size).and_then(|o| at.checked_sub(o)) else {
                    continue;
                };
                records = records.saturating_add(1);
                scan.groups
                    .entry((base, size as u32))
                    .or_default()
                    .insert(number, raw);
            }
        }
        offset = offset.saturating_add(len as u64);
        progress(offset, total);
    }
    scan
}

fn add_names(scan: &mut Scan, current: &[Current], buf: &mut [u8]) {
    let Ok((dir, entries)) = index::parse_orphan_record(buf) else {
        return;
    };
    for e in entries {
        let n = e.file_name;
        let number = record_number(e.reference);
        if n.namespace == NAMESPACE_DOS
            || number < FIRST_USER_RECORD
            || current
                .iter()
                .any(|v| v.names.contains(&(number, dir, n.name.clone())))
        {
            continue;
        }
        if !e.is_directory {
            scan.listed.insert(e.reference, e.size);
        }
        let value = (n.parent, n.name);
        scan.names
            .entry(e.reference)
            .and_modify(|old| {
                if old.as_ref() != Some(&value) {
                    *old = None;
                }
            })
            .or_insert_with(|| Some(value.clone()));
    }
}

/// Số thư mục mà run đầu tiên dẫn tới đúng INDX của nó theo giả thuyết này.
fn verified_dirs(source: &dyn StorageReader, group: &Group, start: u64, cluster: u32) -> usize {
    let clusters = total_clusters(source, start, cluster);
    group
        .iter()
        .filter_map(|(n, r)| Some((*n, r.index.as_ref()?)))
        .take(PROBES)
        .filter(|(number, mapping)| {
            let Some(at) = runs::decode(mapping, 0, clusters)
                .ok()
                .and_then(|r| r.first().and_then(|r| r.lcn))
                .and_then(|lcn| lcn.checked_mul(u64::from(cluster)))
                .and_then(|o| o.checked_add(start))
            else {
                return false;
            };
            let mut buf = vec![0u8; 4096];
            source.read_exact_at(at, &mut buf).is_ok()
                && index::parse_record(&mut buf, *number).is_ok_and(|e| !e.is_empty())
        })
        .count()
}

fn geometry(
    source: &dyn StorageReader,
    group: &Group,
    base: u64,
    candidates: &[Candidate],
    starts: &BTreeSet<u64>,
) -> Option<Geometry> {
    let sizes: BTreeSet<u32> = candidates
        .iter()
        .map(|c| c.boot.cluster_size)
        .chain(CLUSTERS)
        .collect();
    let (mut best, mut score, mut tie) = (None, 0usize, false);
    for &start in starts.iter().filter(|&&s| s <= base) {
        for &cluster in &sizes {
            let n = verified_dirs(source, group, start, cluster);
            if n > score {
                (best, score, tie) = (Some((start, cluster)), n, false);
            } else if n == score && n > 0 {
                tie = true;
            }
        }
    }
    if let (Some((start, cluster_size)), false) = (best, tie) {
        return Some(Geometry {
            start,
            cluster_size,
            verified: true,
        });
    }
    // Không kiểm được: chỉ nhận boot sector đặt $MFT đúng vị trí này.
    candidates
        .iter()
        .find(|c| {
            c.boot
                .mft_lcn
                .checked_mul(u64::from(c.boot.cluster_size))
                .and_then(|o| o.checked_add(c.start))
                == Some(base)
        })
        .map(|c| Geometry {
            start: c.start,
            cluster_size: c.boot.cluster_size,
            verified: false,
        })
}

fn path_of(group: &Group, names: &Names, number: u64, own: &FileName) -> (String, bool) {
    let mut parts = vec![own.name.clone()];
    let mut reference = own.parent;
    let mut seen = HashSet::from([number]);
    let complete = loop {
        let n = record_number(reference);
        if n == ROOT {
            break true;
        }
        if !seen.insert(n) || parts.len() >= MAX_DEPTH {
            break false;
        }
        let wanted = sequence(reference);
        let from_record = group
            .get(&n)
            .filter(|d| {
                d.is_directory
                    && (d.sequence == wanted || (!d.in_use && d.sequence == wanted.wrapping_add(1)))
            })
            .and_then(|d| d.name.as_ref())
            .map(|f| (f.parent, f.name.clone()));
        let found = from_record.or_else(|| names.get(&reference).cloned().flatten());
        let Some((parent, name)) = found else {
            // Giữ các file cùng thư mục đứng cạnh nhau dù không biết tên thư mục.
            parts.push(format!("dir-{n}"));
            break false;
        };
        parts.push(name);
        reference = parent;
    };
    if !complete {
        parts.push(fz_metadata_recovery::ORPHAN.to_string());
    }
    parts.reverse();
    (parts.join("\\"), complete)
}

/// Gộp $DATA từ base record và extension record. `clusters == None`: chưa biết hình học.
/// Số base record -> các extension record của nó, theo thứ tự số record.
type Extensions<'a> = HashMap<u64, Vec<&'a Raw>>;

fn extensions_of(group: &Group) -> Extensions<'_> {
    let mut map = Extensions::new();
    for r in group.values().filter(|r| r.base != 0) {
        map.entry(record_number(r.base)).or_default().push(r);
    }
    map
}

fn data_of(
    extensions: &Extensions<'_>,
    number: u64,
    record: &Raw,
    clusters: Option<u64>,
) -> Option<Data> {
    let extensions = extensions.get(&number).into_iter().flatten().filter(|r| {
        let seq = sequence(r.base);
        seq == record.sequence || (!record.in_use && seq.wrapping_add(1) == record.sequence)
    });
    let mut all: Vec<Run> = Vec::new();
    let mut sizes = None;
    let mut compressed = 0;
    for piece in record.data.iter().chain(extensions.flat_map(|r| &r.data)) {
        match piece {
            RawData::Resident(v) => return Some(Data::Resident(v.clone())),
            RawData::Mapped {
                first_vcn,
                size,
                initialized,
                unit,
                mapping,
            } => {
                if *first_vcn == 0 {
                    sizes = Some((*size, *initialized));
                    compressed = *unit;
                }
                // Chưa biết hình học: giữ kích thước, bỏ run.
                if let Some(total) = clusters {
                    all.extend(runs::decode(mapping, *first_vcn, total).ok()?);
                }
            }
        }
    }
    all.sort_by_key(|r| r.vcn);
    sizes.map(|(size, initialized)| Data::Mapped {
        runs: all,
        size,
        initialized,
        unit: compressed,
    })
}

fn assess(
    volume: &Volume,
    current: &[Current],
    geometry: Option<Geometry>,
    start: u64,
    data: &Data,
) -> (Status, &'static str, Mapping, Allocation) {
    let Data::Mapped { runs, size, .. } = data else {
        return (
            Status::Complete,
            "nội dung nằm trong record cũ còn nguyên",
            Mapping::Resident,
            Allocation::Unknown,
        );
    };
    let Some(geometry) = geometry else {
        return (
            Status::MetadataOnly,
            "chưa xác định được vị trí volume cũ",
            Mapping::None,
            Allocation::Unknown,
        );
    };
    if volume.recoverable_len(data) < *size {
        return (
            Status::Partial,
            "thiếu data run",
            Mapping::Missing,
            Allocation::Unknown,
        );
    }
    let cluster = u64::from(geometry.cluster_size);
    let (mut used, mut all) = (0u64, 0u64);
    for run in runs {
        let Some(lcn) = run.lcn else { continue };
        for c in lcn..lcn.saturating_add(run.clusters) {
            all = all.saturating_add(1);
            let at = c.saturating_mul(cluster).saturating_add(start);
            if in_use_now(current, at, cluster) {
                used = used.saturating_add(1);
            }
        }
    }
    let (allocation, note) = if used > 0 && used == all {
        (
            Allocation::Allocated,
            "filesystem hiện tại đã cấp phát toàn bộ cluster, có thể đã bị ghi đè",
        )
    } else if used > 0 {
        (
            Allocation::Partly,
            "filesystem hiện tại đã cấp phát một phần cluster, có thể đã bị ghi đè",
        )
    } else if geometry.verified {
        (Allocation::Free, "không chứng minh được là chưa bị ghi đè")
    } else {
        (
            Allocation::Free,
            "vị trí volume cũ chỉ là giả định theo boot sector",
        )
    };
    (Status::Unverified, note, Mapping::Full, allocation)
}

const NAME_ONLY: &str = "chỉ còn tên trong index thư mục; record đã bị ghi đè";

/// File còn tên trong INDX nhưng không còn record nào. Gán cho filesystem có file
/// cùng thư mục; không xác định được thì chỉ gán khi có đúng một filesystem.
fn lost_files(
    groups: &[(Option<Geometry>, u32, Group)],
    names: &Names,
    listed: &BTreeMap<u64, u64>,
) -> Vec<Vec<RemnantFile>> {
    let empty = Group::new();
    let mut lost: Vec<Vec<RemnantFile>> = groups.iter().map(|_| Vec::new()).collect();
    if lost.is_empty() {
        lost.push(Vec::new());
    }
    // Tham chiếu thư mục cha -> nhóm duy nhất có record nằm trong đó (`None`: nhiều nhóm).
    let mut owners: HashMap<u64, Option<usize>> = HashMap::new();
    for (i, (_, _, g)) in groups.iter().enumerate() {
        for n in g.values().filter_map(|r| r.name.as_ref()) {
            owners
                .entry(n.parent)
                .and_modify(|old| {
                    if *old != Some(i) {
                        *old = None;
                    }
                })
                .or_insert(Some(i));
        }
    }
    for (&reference, &size) in listed {
        let Some(Some((parent, name))) = names.get(&reference) else {
            continue;
        };
        let (number, wanted) = (record_number(reference), sequence(reference));
        let still_there = groups.iter().any(|(_, _, g)| {
            g.get(&number).is_some_and(|r| {
                r.sequence == wanted || (!r.in_use && r.sequence == wanted.wrapping_add(1))
            })
        });
        if still_there {
            continue;
        }
        let owner = match owners.get(parent) {
            Some(&Some(i)) => i,
            _ if groups.len() <= 1 => 0,
            _ => continue,
        };
        let own = FileName {
            parent: *parent,
            namespace: 1,
            name: name.clone(),
        };
        let group = groups.get(owner).map_or(&empty, |(_, _, g)| g);
        let (path, path_complete) = path_of(group, names, number, &own);
        if let Some(files) = lost.get_mut(owner) {
            files.push(RemnantFile {
                status: Status::MetadataOnly,
                path,
                path_complete,
                size: Some(size),
                record: number,
                data: None,
                carved: None,
                times: None,
                evidence: Evidence {
                    metadata: Metadata::NameOnly,
                    path: if path_complete {
                        PathState::Full
                    } else {
                        PathState::Broken
                    },
                    ..Evidence::default()
                },
                note: NAME_ONLY,
            });
        }
    }
    lost
}

/// Tìm volume, rồi gom record còn sót. Lượt sau chỉ đọc lại khối có cấu trúc NTFS.
pub fn scan(
    source: &dyn StorageReader,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<RemnantReport> {
    let mut wanted = Vec::new();
    let report = crate::scan_with(source, progress, &mut |chunk| {
        wanted.push(has_structures(chunk));
    })?;
    let current = current_volumes(source, &report.candidates);
    let mut found = sweep(source, &current, &wanted, MAX_RECORDS, progress);
    // Nhóm chỉ có file hệ thống (ví dụ $MFTMirr) không có gì để khôi phục.
    found
        .groups
        .retain(|_, g| g.keys().any(|&n| n >= FIRST_USER_RECORD));

    let starts: BTreeSet<u64> = report
        .candidates
        .iter()
        .map(|c| c.start)
        .chain(report.table.iter().map(|p| p.start))
        .chain([0])
        .collect();
    let mut merged: Vec<(Option<Geometry>, u32, Group)> = Vec::new();
    for ((base, record_size), group) in found.groups {
        let shape = geometry(source, &group, base, &report.candidates, &starts);
        let target = merged.iter_mut().find(|(g, size, have)| {
            *g == shape
                && shape.is_some_and(|s| s.verified)
                && *size == record_size
                && group.keys().all(|k| !have.contains_key(k))
        });
        match target {
            Some((_, _, have)) => have.extend(group),
            None => merged.push((shape, record_size, group)),
        }
    }

    let mut lost = lost_files(&merged, &found.names, &found.listed).into_iter();
    let mut filesystems = Vec::new();
    for (shape, record_size, group) in merged {
        let names_only = lost.next().unwrap_or_default();
        let mut fs = RemnantFs {
            geometry: shape,
            record_size,
            files: Vec::new(),
        };
        let Some(volume) = fs.volume(source) else {
            continue;
        };
        let start = shape.map_or(0, |g| g.start);
        let clusters = shape.map(|g| total_clusters(source, g.start, g.cluster_size));
        let extensions = extensions_of(&group);
        for (&number, raw) in &group {
            if raw.base != 0 || raw.is_directory || number < FIRST_USER_RECORD {
                continue;
            }
            let (path, path_complete) = match &raw.name {
                Some(n) => path_of(&group, &found.names, number, n),
                None => (
                    format!("{}\\record-{number}", fz_metadata_recovery::ORPHAN),
                    false,
                ),
            };
            let data = data_of(&extensions, number, raw, clusters);
            let (status, note, mapping, allocation) = match &data {
                _ if raw.unsupported => (
                    Status::MetadataOnly,
                    "file mã hoá EFS hoặc kiểu nén chưa hỗ trợ",
                    Mapping::None,
                    Allocation::Unknown,
                ),
                None => (
                    Status::MetadataOnly,
                    "không đọc được $DATA",
                    Mapping::None,
                    Allocation::Unknown,
                ),
                Some(d) => assess(&volume, &current, shape, start, d),
            };
            fs.files.push(RemnantFile {
                status,
                path,
                path_complete,
                size: data.as_ref().map(Data::size),
                record: number,
                data: data.filter(|_| status != Status::MetadataOnly),
                carved: None,
                times: raw.times,
                evidence: Evidence {
                    metadata: Metadata::Record,
                    path: if path_complete {
                        PathState::Full
                    } else {
                        PathState::Broken
                    },
                    mapping,
                    allocation,
                    // Vị trí volume cũ chỉ là giả định thì không nâng lên `Complete`.
                    may_complete: shape.is_some_and(|g| g.verified),
                },
                note,
            });
        }
        fs.files.extend(names_only);
        if !fs.files.is_empty() {
            filesystems.push(fs);
        }
    }
    // Không còn record nào nhưng INDX vẫn kể được tên.
    let files: Vec<RemnantFile> = lost.flatten().collect();
    if !files.is_empty() {
        filesystems.push(RemnantFs {
            geometry: None,
            record_size: 1024,
            files,
        });
    }
    Ok(RemnantReport {
        unreadable: report.unreadable,
        skipped_records: found.skipped,
        current_volumes: current.iter().map(|c| c.start).collect(),
        filesystems,
    })
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
mod limit_tests {
    use super::*;

    /// MFT record nhỏ nhất đọc được: không có attribute nào.
    fn empty_record(number: u32) -> Vec<u8> {
        let mut r = vec![0u8; 1024];
        r[..4].copy_from_slice(b"FILE");
        r[4] = 0x30;
        r[6] = 3;
        r[0x10] = 1;
        r[0x14] = 0x38;
        r[0x16] = 1;
        r[0x18] = 0x40;
        r[0x2C..0x30].copy_from_slice(&number.to_le_bytes());
        r[0x30] = 1;
        r[510] = 1;
        r[1022] = 1;
        r[0x38..0x3C].fill(0xFF);
        r
    }

    struct Memory(Vec<u8>);
    impl StorageReader for Memory {
        fn len(&self) -> u64 {
            self.0.len() as u64
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
            let data = self.0.get(offset as usize..).unwrap_or(&[]);
            let n = data.len().min(buf.len());
            buf[..n].copy_from_slice(&data[..n]);
            Ok(n)
        }
    }

    #[test]
    fn records_over_the_limit_are_counted_not_hidden() {
        // Record số N nằm tại byte N * 1024 kể từ đầu $MFT.
        let mut bytes = vec![0u8; 24 * 1024];
        bytes.extend((24..29).flat_map(empty_record));
        let disk = Memory(bytes);
        let found = sweep(&disk, &[], &[true], 3, &mut |_, _| {});
        let kept: usize = found.groups.values().map(|g| g.len()).sum();
        assert_eq!((kept, found.skipped), (3, 2));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(sequence: u16, base: u64, first_vcn: u64, byte: u8) -> Raw {
        Raw {
            sequence,
            in_use: true,
            is_directory: false,
            base,
            name: None,
            // Run list: `byte` cluster, bắt đầu tại LCN 1.
            data: vec![RawData::Mapped {
                first_vcn,
                size: 8192,
                initialized: 8192,
                unit: 0,
                mapping: vec![0x11, byte, 1, 0],
            }],
            index: None,
            unsupported: false,
            times: None,
        }
    }

    #[test]
    fn data_joins_only_own_extensions() {
        let base = 40u64 | (3 << 48);
        let group = Group::from([
            (40, raw(3, 0, 0, 1)),
            (41, raw(1, base, 1, 1)),
            // Sai sequence và khác base: không được gộp.
            (42, raw(1, 40 | (9 << 48), 2, 1)),
            (43, raw(1, 99 | (3 << 48), 3, 1)),
        ]);
        let record = group.get(&40).unwrap();
        let Some(Data::Mapped { runs, size, .. }) =
            data_of(&extensions_of(&group), 40, record, Some(100))
        else {
            panic!("thiếu $DATA");
        };
        assert_eq!(size, 8192);
        assert_eq!(runs.iter().map(|r| r.vcn).collect::<Vec<_>>(), [0, 1]);
    }
}
