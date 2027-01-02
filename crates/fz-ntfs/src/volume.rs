//! Đọc MFT record và dữ liệu theo data run trên một volume.

use std::io::Write;

use fz_core::{Error, Result};
use fz_storage::StorageReader;

use crate::boot::BootSector;
use crate::lznt1;
use crate::record::{self, Body, ATTR_DATA};
use crate::runs::Run;

/// Nội dung của stream $DATA không tên.
#[derive(Debug, Clone)]
pub enum Data {
    Resident(Vec<u8>),
    Mapped {
        runs: Vec<Run>,
        size: u64,
        initialized: u64,
        /// Số cluster của một đơn vị nén LZNT1; 0 nếu không nén.
        unit: u32,
    },
}

impl Data {
    pub fn size(&self) -> u64 {
        match self {
            Data::Resident(v) => v.len() as u64,
            Data::Mapped { size, .. } => *size,
        }
    }
}

pub struct Volume<'a> {
    source: &'a dyn StorageReader,
    start: u64,
    pub boot: BootSector,
    mft: Vec<Run>,
    /// Sequence của record 0 ở bản đã dùng để đọc bố cục ($MFT hoặc $MFTMirr).
    mft_sequence: u16,
    pub record_count: u64,
    /// $MFT khai báo lớn hơn phần đã map (ví dụ cần $ATTRIBUTE_LIST).
    pub mft_truncated: bool,
}

const CHUNK: u64 = 64 * 1024;

impl<'a> Volume<'a> {
    pub fn open(source: &'a dyn StorageReader, start: u64) -> Result<Self> {
        let mut sector = [0u8; 512];
        source.read_exact_at(start, &mut sector)?;
        Self::open_with(source, start, BootSector::parse(&sector)?)
    }

    /// Mở volume bắt đầu tại `start` bằng boot sector lấy từ nơi khác (bản backup).
    pub fn open_with(source: &'a dyn StorageReader, start: u64, boot: BootSector) -> Result<Self> {
        // Record 0 hỏng thì dùng bản trong $MFTMirr.
        let (data_size, mft, mft_sequence) = mft_layout(source, start, &boot, boot.mft_lcn)
            .or_else(|e| mft_layout(source, start, &boot, boot.mft_mirror_lcn).map_err(|_| e))?;
        if mft_belongs(source, start, &boot) == Some(false) {
            return Err(Error::Invalid(
                "$MFT tại vị trí này thuộc filesystem khác ($Bitmap không khớp kích thước volume)",
            ));
        }
        let mut volume = Self {
            source,
            start,
            boot,
            mft,
            mft_sequence,
            record_count: 0,
            mft_truncated: false,
        };
        volume.extend_mft(data_size);
        let mapped = mapped_bytes(&volume.mft, volume.boot.cluster_size);
        volume.record_count = data_size
            .min(mapped)
            .checked_div(u64::from(volume.boot.record_size))
            .unwrap_or(0);
        volume.mft_truncated = data_size > mapped;
        Ok(volume)
    }

    /// Volume không có $MFT dùng được, chỉ để đọc data run theo hình học cho trước.
    pub fn without_mft(source: &'a dyn StorageReader, start: u64, boot: BootSector) -> Self {
        Self {
            source,
            start,
            boot,
            mft: Vec::new(),
            mft_sequence: 0,
            record_count: 0,
            mft_truncated: false,
        }
    }

    /// Các khoảng byte tuyệt đối [đầu, cuối) mà $MFT đang chiếm.
    pub fn mft_extents(&self) -> Vec<(u64, u64)> {
        let cluster = u64::from(self.boot.cluster_size);
        self.mft
            .iter()
            .filter_map(|r| {
                let at = r.lcn?.checked_mul(cluster)?.checked_add(self.start)?;
                Some((at, at.checked_add(r.clusters.checked_mul(cluster)?)?))
            })
            .collect()
    }

    /// Đọc record đã áp dụng fixup. `Ok(None)` nếu slot chưa từng là FILE record.
    pub fn read_record(&self, number: u64) -> Result<Option<Vec<u8>>> {
        let size = self.boot.record_size;
        let offset = number
            .checked_mul(u64::from(size))
            .ok_or(Error::Invalid("số record"))?;
        let mut buf = vec![0u8; size as usize];
        self.read_mapped(&self.mft, offset, &mut buf)?;
        if buf.get(..4) != Some(b"FILE".as_slice()) {
            return Ok(None);
        }
        record::apply_fixup(&mut buf)?;
        Ok(Some(buf))
    }

    /// Đọc `buf.len()` byte tại `offset` logic của một stream.
    fn read_mapped(&self, runs: &[Run], offset: u64, buf: &mut [u8]) -> Result<()> {
        let cluster = u64::from(self.boot.cluster_size);
        let mut done = 0usize;
        while done < buf.len() {
            let at = offset
                .checked_add(done as u64)
                .ok_or(Error::Invalid("offset stream"))?;
            let vcn = at.checked_div(cluster).unwrap_or(0);
            let index = runs.partition_point(|r| r.vcn.saturating_add(r.clusters) <= vcn);
            let run = runs
                .get(index)
                .filter(|r| r.vcn <= vcn)
                .ok_or(Error::Invalid("thiếu data run"))?;
            let inside = at.saturating_sub(run.vcn.saturating_mul(cluster));
            let left = run.clusters.saturating_mul(cluster).saturating_sub(inside);
            let take = usize::try_from(left)
                .unwrap_or(usize::MAX)
                .min(buf.len().saturating_sub(done));
            let end = done.saturating_add(take);
            let part = buf
                .get_mut(done..end)
                .ok_or(Error::Invalid("vị trí buffer"))?;
            match run.lcn {
                None => part.fill(0),
                Some(lcn) => {
                    let disk = lcn
                        .checked_mul(cluster)
                        .and_then(|o| o.checked_add(inside))
                        .and_then(|o| o.checked_add(self.start))
                        .ok_or(Error::Invalid("offset cluster"))?;
                    self.source.read_exact_at(disk, part)?;
                }
            }
            done = end;
        }
        Ok(())
    }

    /// Nén LZNT1 theo đơn vị: toàn sparse là số 0, cấp phát đủ là dữ liệu thô,
    /// cấp phát một phần là dữ liệu nén ở đầu đơn vị.
    fn copy_compressed(
        &self,
        runs: &[Run],
        unit: u32,
        len: u64,
        initialized: u64,
        out: &mut dyn Write,
        mut lost: Option<&mut Vec<(u64, u64)>>,
    ) -> Result<()> {
        let cluster = u64::from(self.boot.cluster_size);
        let unit_bytes = cluster
            .checked_mul(u64::from(unit))
            .filter(|b| (1..=65536).contains(b))
            .ok_or(Error::Invalid("đơn vị nén"))?;
        let mut pos = 0u64;
        while pos < len {
            let first = pos.checked_div(cluster).unwrap_or(0);
            let last = first.saturating_add(u64::from(unit));
            let allocated: u64 = runs
                .iter()
                .filter(|r| r.lcn.is_some())
                .map(|r| {
                    let end = r.vcn.saturating_add(r.clusters).min(last);
                    end.saturating_sub(r.vcn.max(first))
                })
                .sum();
            let unit_data = if allocated == 0 {
                Ok(vec![0u8; unit_bytes as usize])
            } else {
                let stored = allocated.saturating_mul(cluster).min(unit_bytes);
                let mut raw = vec![0u8; stored as usize];
                self.read_mapped(runs, pos, &mut raw).and_then(|()| {
                    if stored < unit_bytes {
                        lznt1::decompress(&raw, unit_bytes as usize)
                    } else {
                        Ok(raw)
                    }
                })
            };
            let bytes = match (unit_data, lost.as_deref_mut()) {
                (Ok(bytes), _) => bytes,
                // Không đọc hoặc không giải nén được: cả đơn vị nén bị mất.
                (Err(_), Some(lost)) => {
                    add_range(lost, pos, unit_bytes.min(len.saturating_sub(pos)));
                    vec![0u8; unit_bytes as usize]
                }
                (Err(e), None) => return Err(e),
            };
            let take = unit_bytes.min(len.saturating_sub(pos));
            let valid = take.min(initialized.saturating_sub(pos));
            out.write_all(
                bytes
                    .get(..valid as usize)
                    .ok_or(Error::Invalid("đơn vị nén"))?,
            )?;
            out.write_all(&vec![0u8; take.saturating_sub(valid) as usize])?;
            pos = pos.saturating_add(take);
        }
        Ok(())
    }

    /// $MFT quá phân mảnh để mô tả trong record 0: lấy phần còn lại từ extension record
    /// của nó, vốn nằm trong đoạn $MFT đã map được.
    fn extend_mft(&mut self, data_size: u64) {
        let record = u64::from(self.boot.record_size);
        loop {
            let mapped = mapped_bytes(&self.mft, self.boot.cluster_size);
            if mapped >= data_size {
                break;
            }
            let next = mapped
                .checked_div(u64::from(self.boot.cluster_size))
                .unwrap_or(0);
            let count = mapped.checked_div(record).unwrap_or(0);
            let Some(more) = (1..count).find_map(|n| self.mft_extension(n, next)) else {
                break;
            };
            self.mft.extend(more);
        }
    }

    fn mft_extension(&self, number: u64, first: u64) -> Option<Vec<Run>> {
        let buf = self.read_record(number).ok()??;
        let rec = record::parse(&buf).ok()?;
        // Phải trỏ về đúng đời hiện tại của record 0.
        if rec.base == 0
            || rec.base & 0x0000_FFFF_FFFF_FFFF != 0
            || (rec.base >> 48) != u64::from(self.mft_sequence)
        {
            return None;
        }
        let attr = rec.attributes.iter().find(|a| {
            a.type_code == ATTR_DATA
                && !a.named
                && matches!(a.body, Body::NonResident { first_vcn, .. } if first_vcn == first)
        })?;
        attr.runs(self.boot.total_clusters())
            .ok()
            .filter(|r| !r.is_empty())
    }

    /// Số byte đầu của stream mà các run phủ được.
    pub fn recoverable_len(&self, data: &Data) -> u64 {
        match data {
            Data::Resident(v) => v.len() as u64,
            Data::Mapped { runs, size, .. } => {
                mapped_bytes(runs, self.boot.cluster_size).min(*size)
            }
        }
    }

    /// Chỉ đọc những phần đã cấp phát của một stream thưa, theo từng khối là bội của
    /// 4 KiB. Đoạn không đọc được thì bỏ qua. Dừng ở `limit` byte.
    pub fn read_allocated(&self, data: &Data, limit: u64, visit: &mut dyn FnMut(&[u8])) {
        let Data::Mapped { runs, .. } = data else {
            if let Data::Resident(v) = data {
                visit(v);
            }
            return;
        };
        let cluster = u64::from(self.boot.cluster_size);
        let mut buf = vec![0u8; CHUNK as usize];
        let mut left = limit;
        for run in runs.iter().filter(|r| r.lcn.is_some()) {
            let start = run.vcn.saturating_mul(cluster);
            let bytes = run.clusters.saturating_mul(cluster);
            let mut done = 0u64;
            while done < bytes && left > 0 {
                let n = CHUNK.min(bytes.saturating_sub(done)).min(left);
                let Some(part) = buf.get_mut(..n as usize) else {
                    return;
                };
                if self
                    .read_mapped(runs, start.saturating_add(done), part)
                    .is_ok()
                {
                    visit(part);
                }
                done = done.saturating_add(n);
                left = left.saturating_sub(n);
            }
        }
    }

    /// Như `copy_data`, nhưng khoảng không đọc được thì ghi 0 và đi tiếp. Trả về các
    /// khoảng (offset trong file, độ dài) đã phải ghi 0.
    pub fn copy_data_lossy(&self, data: &Data, out: &mut dyn Write) -> Result<Vec<(u64, u64)>> {
        let mut lost = Vec::new();
        match data {
            Data::Resident(v) => out.write_all(v)?,
            Data::Mapped {
                runs,
                initialized,
                unit,
                ..
            } if *unit > 0 => {
                let len = self.recoverable_len(data);
                self.copy_compressed(runs, *unit, len, *initialized, out, Some(&mut lost))?;
            }
            Data::Mapped {
                runs, initialized, ..
            } => {
                let len = self.recoverable_len(data);
                let mut pos = 0u64;
                let mut buf = vec![0u8; CHUNK as usize];
                while pos < len {
                    let n = CHUNK.min(len.saturating_sub(pos));
                    let part = buf
                        .get_mut(..n as usize)
                        .ok_or(Error::Invalid("vị trí buffer"))?;
                    let valid = n.min(initialized.saturating_sub(pos)) as usize;
                    let (head, tail) = part
                        .split_at_mut_checked(valid)
                        .ok_or(Error::Invalid("vị trí buffer"))?;
                    if self.read_mapped(runs, pos, head).is_err() {
                        self.read_pieces(runs, pos, head, &mut lost)?;
                    }
                    tail.fill(0);
                    out.write_all(part)?;
                    pos = pos.saturating_add(n);
                }
            }
        }
        Ok(lost)
    }

    /// Đọc lại từng khối 4096 rồi 512 byte để chỉ mất đúng phần hỏng.
    fn read_pieces(
        &self,
        runs: &[Run],
        offset: u64,
        buf: &mut [u8],
        lost: &mut Vec<(u64, u64)>,
    ) -> Result<()> {
        let mut at = offset;
        for block in buf.chunks_mut(4096) {
            let size = block.len() as u64;
            if self.read_mapped(runs, at, block).is_err() {
                let mut sector_at = at;
                for sector in block.chunks_mut(512) {
                    match self.read_mapped(runs, sector_at, sector) {
                        Ok(()) => {}
                        Err(Error::Io(_) | Error::OutOfBounds { .. }) => {
                            sector.fill(0);
                            add_range(lost, sector_at, sector.len() as u64);
                        }
                        Err(e) => return Err(e),
                    }
                    sector_at = sector_at.saturating_add(sector.len() as u64);
                }
            }
            at = at.saturating_add(size);
        }
        Ok(())
    }

    /// Ghi nội dung ra `out`. Phần sau initialized size được ghi là 0 như NTFS.
    pub fn copy_data(&self, data: &Data, out: &mut dyn Write) -> Result<()> {
        match data {
            Data::Resident(v) => out.write_all(v)?,
            Data::Mapped {
                runs,
                initialized,
                unit,
                ..
            } if *unit > 0 => {
                let len = self.recoverable_len(data);
                self.copy_compressed(runs, *unit, len, *initialized, out, None)?;
            }
            Data::Mapped {
                runs, initialized, ..
            } => {
                let len = self.recoverable_len(data);
                let mut pos = 0u64;
                let mut buf = vec![0u8; CHUNK as usize];
                while pos < len {
                    let n = CHUNK.min(len.saturating_sub(pos));
                    let part = buf
                        .get_mut(..n as usize)
                        .ok_or(Error::Invalid("vị trí buffer"))?;
                    let valid = n.min(initialized.saturating_sub(pos)) as usize;
                    let (head, tail) = part
                        .split_at_mut_checked(valid)
                        .ok_or(Error::Invalid("vị trí buffer"))?;
                    self.read_mapped(runs, pos, head)?;
                    tail.fill(0);
                    out.write_all(part)?;
                    pos = pos.saturating_add(n);
                }
            }
        }
        Ok(())
    }
}

/// $MFT tại `boot.mft_lcn` có thuộc đúng filesystem này không, xét theo kích thước $Bitmap.
/// `None` nếu record 6 không đọc được nên không kết luận được.
pub fn mft_belongs(source: &dyn StorageReader, start: u64, boot: &BootSector) -> Option<bool> {
    let at = boot
        .mft_lcn
        .checked_mul(u64::from(boot.cluster_size))?
        .checked_add(start)?
        .checked_add(u64::from(boot.record_size).checked_mul(6)?)?;
    let mut buf = vec![0u8; boot.record_size as usize];
    source.read_exact_at(at, &mut buf).ok()?;
    record::apply_fixup(&mut buf).ok()?;
    let rec = record::parse(&buf).ok()?;
    let attr = rec
        .attributes
        .iter()
        .find(|a| a.type_code == ATTR_DATA && !a.named)?;
    let Body::NonResident { data_size, .. } = attr.body else {
        return None;
    };
    // Một bit mỗi cluster, làm tròn lên bội số 8 byte.
    let need = boot.total_clusters().div_ceil(8);
    Some((need..=need.saturating_add(8)).contains(&data_size))
}

/// (data size, data run) của $MFT, đọc từ record 0 tại cluster `lcn`.
fn mft_layout(
    source: &dyn StorageReader,
    start: u64,
    boot: &BootSector,
    lcn: u64,
) -> Result<(u64, Vec<Run>, u16)> {
    let at = lcn
        .checked_mul(u64::from(boot.cluster_size))
        .and_then(|o| o.checked_add(start))
        .ok_or(Error::Invalid("offset MFT"))?;
    let mut buf = vec![0u8; boot.record_size as usize];
    source.read_exact_at(at, &mut buf)?;
    record::apply_fixup(&mut buf)?;
    let first = record::parse(&buf)?;
    let attr = first
        .attributes
        .iter()
        .find(|a| a.type_code == ATTR_DATA && !a.named)
        .ok_or(Error::Invalid("$MFT không có $DATA"))?;
    let Body::NonResident { data_size, .. } = attr.body else {
        return Err(Error::Invalid("$DATA của $MFT phải non-resident"));
    };
    let runs = attr.runs(boot.total_clusters())?;
    Ok((data_size, runs, first.sequence))
}

/// Thêm một khoảng, gộp với khoảng liền trước.
fn add_range(ranges: &mut Vec<(u64, u64)>, at: u64, len: u64) {
    match ranges.last_mut() {
        Some(last) if last.0.saturating_add(last.1) == at => last.1 = last.1.saturating_add(len),
        _ => ranges.push((at, len)),
    }
}

/// Số byte liên tục tính từ VCN 0 mà các run mô tả.
fn mapped_bytes(runs: &[Run], cluster_size: u32) -> u64 {
    let mut next = 0u64;
    for run in runs {
        if run.vcn != next {
            break;
        }
        next = next.saturating_add(run.clusters);
    }
    next.saturating_mul(u64::from(cluster_size))
}
