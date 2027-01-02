//! Quét NTFS ngay trên thiết bị đang mở chỉ đọc, ghi file cứu được sang đĩa khác.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use fz_core::{Evidence, Result as FzResult, Status};
use fz_integrity::Sha256;
use fz_ntfs::catalog::{Bitmap, Catalog};
use fz_ntfs::volume::{Data, Volume};
use fz_recovery::{Report, Target, Written};
use fz_storage::{CachedReader, StorageReader};
use fz_windows::Device;

use crate::{human, line, save, timestamp, App};

/// Cho `CachedReader` và bộ tạo ảnh mượn thiết bị.
pub(crate) struct Borrowed<'a>(pub(crate) &'a dyn Device);

impl StorageReader for Borrowed<'_> {
    fn len(&self) -> u64 {
        self.0.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> FzResult<usize> {
        self.0.read_at(offset, buf)
    }
}

/// Kết quả của một mục sau khi ghi: những gì thật sự đọc được.
#[derive(Default)]
struct Outcome {
    /// `None`: không ghi được nội dung.
    written: Option<Written>,
    /// Số đoạn trên đĩa theo metadata; 0 nếu không biết hoặc dữ liệu nằm trong MFT.
    fragments: usize,
    /// Đã thử đọc nội dung (người dùng chọn lưu file).
    tried: bool,
    /// `Some` khi có thư mục bản gốc để so.
    matches_original: Option<bool>,
}

impl Outcome {
    fn class(&self) -> String {
        let Some(w) = &self.written else {
            return if self.tried {
                "chỉ còn metadata".into()
            } else {
                "chưa đọc nội dung".into()
            };
        };
        match self.matches_original {
            Some(true) => "khớp SHA-256 bản gốc".into(),
            _ if !w.lost.is_empty() => "có vùng không đọc được (đã ghi 0)".into(),
            _ if w.all_zero => "nội dung toàn số 0 (nghi đã TRIM)".into(),
            _ if w.zero_blocks > 0 => format!(
                "có {}/{} khối 4 KB toàn số 0 (nghi mất một phần)",
                w.zero_blocks, w.blocks
            ),
            Some(false) => "đọc được nhưng không khớp bản gốc nào".into(),
            None => "đọc được, chưa xác minh".into(),
        }
    }
}

/// Số đơn vị 100 ns từ 1601 tới bây giờ.
fn filetime_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_nanos() / 100).ok())
        .unwrap_or(0)
        .saturating_add(116_444_736_000_000_000)
}

/// Đường dẫn tương đối của bản gốc trùng với phần cuối đường dẫn cứu được.
fn same_path(recovered: &str, relative: &str) -> bool {
    let clean = |s: &str| s.replace('/', "\\").to_lowercase();
    format!("\\{}", clean(recovered)).ends_with(&format!("\\{}", clean(relative)))
}

fn yes_no(v: Option<bool>, yes: &'static str, no: &'static str) -> &'static str {
    match v {
        Some(true) => yes,
        Some(false) => no,
        None => "không truy vấn được",
    }
}

struct Found {
    status: Status,
    place: &'static str,
    path: String,
    size: Option<u64>,
    content_record: Option<u64>,
    evidence: Evidence,
    deleted_at: Option<u64>,
    note: &'static str,
}

fn boot_name(source: &dyn StorageReader, start: u64) -> FzResult<[u8; 8]> {
    let mut sector = [0u8; 512];
    source.read_exact_at(start, &mut sector)?;
    let mut name = [0u8; 8];
    for (to, from) in name.iter_mut().zip(sector.iter().skip(3)) {
        *to = *from;
    }
    Ok(name)
}

/// Những gì khác nhau giữa quét thiết bị và quét ảnh đĩa.
struct Job {
    sector: u64,
    /// Serial của đĩa gốc khi nguồn là ảnh, để dò lại trước lúc ghi.
    image_of: Option<String>,
    /// Đĩa tuyệt đối không được ghi lên.
    protected: Vec<u32>,
    /// Ký tự ổ nằm trên đĩa nguồn, để báo trước cho người dùng.
    source_volumes: String,
    details: String,
    conditions: Vec<String>,
    /// Phần đuôi của tên báo cáo.
    name: String,
    recycle: bool,
    reports: PathBuf,
}

fn minutes_text(minutes: Option<u64>) -> String {
    minutes.map_or("không rõ".into(), |m| format!("{m} phút"))
}

struct Volumes {
    /// (offset, kích thước) của các volume NTFS.
    ntfs: Vec<(u64, u64)>,
    bitlocker: bool,
    /// Mỗi offset đã xét và thấy gì ở đó; in ra khi không tìm được volume.
    checked: Vec<String>,
}

/// Volume NTFS theo mọi bảng phân vùng đọc được (hoặc cả đĩa không chia vùng).
fn volumes(source: &dyn StorageReader, sector_size: u64) -> Volumes {
    let table = fz_partition::read_all(source, sector_size);
    let mut starts: Vec<(u64, u64, &str)> =
        table.iter().map(|p| (p.start, p.size, p.scheme)).collect();
    starts.push((0, source.len(), "đầu đĩa"));
    starts.sort_by_key(|p| p.0);
    starts.dedup_by_key(|p| p.0);
    let mut found = Volumes {
        ntfs: Vec::new(),
        bitlocker: false,
        checked: Vec::new(),
    };
    for (start, size, scheme) in starts {
        let what = match boot_name(source, start) {
            Ok(name) => {
                if name == *b"NTFS    " {
                    found.ntfs.push((start, size));
                }
                found.bitlocker |= name == *b"-FVE-FS-";
                format!("\"{}\"", name.escape_ascii())
            }
            Err(e) => format!("KHÔNG ĐỌC ĐƯỢC: {e}"),
        };
        found.checked.push(format!(
            "{scheme}: offset {start}, {} byte, boot sector: {what}",
            size
        ));
    }
    found
}

fn file_hash(path: &Path) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let mut hash = Sha256::new();
    let mut buf = vec![0; 1 << 20];
    loop {
        match io::Read::read(&mut file, &mut buf) {
            Ok(0) => return Some(hash.finish_hex()),
            Ok(n) => hash.update(buf.get(..n)?),
            Err(_) => return None,
        }
    }
}

/// Mọi file thường dưới `root` (không đi theo link).
fn files_under(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            match entry.file_type() {
                Ok(t) if t.is_dir() => pending.push(entry.path()),
                Ok(t) if t.is_file() => found.push(entry.path()),
                _ => {}
            }
        }
    }
    found
}

const SHOWN: usize = 40;

impl<R: BufRead, W: Write> App<'_, R, W> {
    /// Mục [11]: tìm file đã xoá, phục hồi, và chấm điểm nếu có bản gốc.
    pub(crate) fn recover(&mut self) -> io::Result<()> {
        let Some(drive) = self.choose()? else {
            return Ok(());
        };
        writeln!(self.out, "\n{}", crate::details(&drive))?;
        let Some(allow_system) = self.gate(&drive)? else {
            return Ok(());
        };
        if drive.offline != Some(true) && !drive.mounts.is_empty() {
            writeln!(
                self.out,
                "Nên đặt đĩa Offline trước (Disk Management) để Windows không ghi đè lên vùng đã xoá.\n\
                 Nếu vẫn để Online, thay đổi mới nhất có thể chưa được ghi xuống đĩa."
            )?;
        }
        let Some((recycle, minutes)) = self.ask_scope()? else {
            return Ok(());
        };
        let Some(reports) = self.report_folder(&[drive.number])? else {
            return Ok(());
        };
        let prompt = format!("Quét {}. Gõ c để bắt đầu: ", line(&drive));
        if !matches!(self.ask(&prompt)?.as_deref(), Some("c" | "C")) {
            writeln!(self.out, "Đã huỷ.")?;
            return Ok(());
        }
        writeln!(self.out, "Đang mở thiết bị...")?;
        let device = match self.host.open(&drive, allow_system) {
            Ok(d) => d,
            Err(e) => {
                writeln!(self.out, "Lỗi: {e}")?;
                return Ok(());
            }
        };
        let trim = self.host.trim_state(&drive);
        let job = Job {
            sector: u64::from(drive.logical_sector),
            image_of: None,
            protected: vec![drive.number],
            source_volumes: drive
                .mounts
                .iter()
                .filter(|m| !m.starts_with('('))
                .cloned()
                .collect::<Vec<_>>()
                .join(" "),
            details: crate::details(&drive),
            conditions: vec![
                format!(
                    "TRIM của Windows (NTFS): {}",
                    yes_no(trim.windows, "bật", "tắt")
                ),
                format!(
                    "Thiết bị báo hỗ trợ TRIM: {}",
                    yes_no(trim.device, "có", "không")
                ),
                format!(
                    "Từ lúc xoá đến lúc quét (người dùng nhập): {}",
                    minutes_text(minutes)
                ),
            ],
            name: format!("disk{}-recover", drive.number),
            recycle,
            reports,
        };
        let source = CachedReader::new(Borrowed(device.as_ref()));
        self.analyse(&source, job, &|| device.still_present())
    }

    /// Chọn phạm vi tìm và hỏi thời gian từ lúc xoá. `None`: người dùng bỏ.
    fn ask_scope(&mut self) -> io::Result<Option<(bool, Option<u64>)>> {
        writeln!(
            self.out,
            "\n  1. File trong Thùng rác (kể cả đã Empty)\n  2. Mọi file đã xoá"
        )?;
        let recycle = match self.ask("Chọn (Enter = 1): ")?.as_deref() {
            Some("" | "1") => true,
            Some("2") => false,
            _ => {
                writeln!(self.out, "Đã huỷ.")?;
                return Ok(None);
            }
        };
        let minutes = self
            .ask("Đã xoá cách đây bao nhiêu phút? (Enter = không rõ): ")?
            .and_then(|t| t.parse::<u64>().ok());
        Ok(Some((recycle, minutes)))
    }

    /// Mục [13]: phục hồi từ ảnh đĩa đã tạo ở mục [12].
    pub(crate) fn recover_image(&mut self) -> io::Result<()> {
        let Some(text) = self.ask("Đường dẫn file ảnh đã tạo ở mục [12] (Enter để quay lại): ")?
        else {
            return Ok(());
        };
        if text.is_empty() {
            return Ok(());
        }
        let path = PathBuf::from(text.trim_matches('"'));
        let opened = fz_imaging::load_map(&path)
            .and_then(|(id, map)| Ok((id, map, fz_imaging::open(&path)?)));
        let (id, map, image) = match opened {
            Ok(v) => v,
            Err(e) => {
                writeln!(
                    self.out,
                    "Không mở được (cần file ảnh kèm file .fzmap): {e}"
                )?;
                return Ok(());
            }
        };
        let Some(protected) = self.source_disks(&id)? else {
            return Ok(());
        };
        let sector = u64::from(id.sector);
        let missing = map
            .count(fz_imaging::State::Failed)
            .saturating_add(map.count(fz_imaging::State::Skipped))
            .saturating_add(map.count(fz_imaging::State::NotRead))
            .saturating_mul(sector);
        let about = format!(
            "Nguồn: ảnh đĩa {}\nĐĩa gốc: {} – {} – {} byte\nCòn thiếu trong ảnh: {missing} byte",
            path.display(),
            id.model,
            id.serial,
            id.length
        );
        writeln!(self.out, "{about}")?;
        let Some((recycle, minutes)) = self.ask_scope()? else {
            return Ok(());
        };
        let Some(reports) = self.report_folder(&protected)? else {
            return Ok(());
        };
        let job = Job {
            sector,
            image_of: Some(id.serial.clone()),
            source_volumes: String::new(),
            protected,
            details: about,
            conditions: vec![format!(
                "Từ lúc xoá đến lúc tạo ảnh (người dùng nhập): {}",
                minutes_text(minutes)
            )],
            name: "image-recover".into(),
            recycle,
            reports,
        };
        let source = CachedReader::new(image);
        self.analyse(&source, job, &|| true)
    }

    /// Những đĩa không được ghi lên khi phục hồi từ ảnh của `id`. Không nhận ra đĩa
    /// gốc thì người dùng phải chỉ ra, hoặc xác nhận đã tháo. `None`: không tiếp tục.
    fn source_disks(&mut self, id: &fz_imaging::Identity) -> io::Result<Option<Vec<u32>>> {
        let list = match self.host.drives() {
            Ok(list) => list,
            Err(e) => {
                writeln!(self.out, "Không liệt kê được đĩa nên không tiếp tục: {e}")?;
                return Ok(None);
            }
        };
        let same_serial: Vec<u32> = list
            .iter()
            .filter(|d| d.identity == id.serial)
            .map(|d| d.number)
            .collect();
        if !same_serial.is_empty() {
            return Ok(Some(same_serial));
        }
        writeln!(
            self.out,
            "Không thấy đĩa nào có serial của đĩa gốc. Đầu đọc khác có thể báo serial khác."
        )?;
        for d in &list {
            writeln!(self.out, "  {}", line(d))?;
        }
        let Some(text) =
            self.ask("Đĩa gốc còn cắm thì gõ số đĩa của nó; đã tháo thì gõ THAO (Enter để huỷ): ")?
        else {
            return Ok(None);
        };
        // Đĩa cùng model và dung lượng vẫn được giữ, dù người dùng trả lời thế nào.
        let mut protected: Vec<u32> = list
            .iter()
            .filter(|d| d.size == id.length && d.model == id.model)
            .map(|d| d.number)
            .collect();
        if matches!(text.as_str(), "THAO" | "thao") {
            // Số không thuộc đĩa nào: `check_output` vẫn chạy, nên đường dẫn mạng và
            // đích không xác định được vẫn bị từ chối.
            protected.push(u32::MAX);
        } else {
            let chosen = text
                .parse::<u32>()
                .ok()
                .filter(|n| list.iter().any(|d| d.number == *n));
            let Some(number) = chosen else {
                writeln!(self.out, "Đã huỷ.")?;
                return Ok(None);
            };
            protected.push(number);
        }
        Ok(Some(protected))
    }

    fn analyse(
        &mut self,
        source: &dyn StorageReader,
        job: Job,
        present: &dyn Fn() -> bool,
    ) -> io::Result<()> {
        let Volumes {
            ntfs: list,
            bitlocker,
            checked,
        } = volumes(source, job.sector);
        if bitlocker {
            writeln!(self.out, "Có phân vùng BitLocker: chưa hỗ trợ.")?;
        }
        if list.is_empty() {
            writeln!(
                self.out,
                "Không thấy volume NTFS nào theo bảng phân vùng. (FAT32 và exFAT chưa hỗ trợ; \
                 ổ bị format hay mất phân vùng cần chức năng khác.)\nĐã xét:"
            )?;
            for line in &checked {
                writeln!(self.out, "  {line}")?;
            }
            writeln!(self.out, "Hãy chụp màn hình phần này để báo lỗi.")?;
            return Ok(());
        }
        for (i, (start, size)) in list.iter().enumerate() {
            writeln!(
                self.out,
                "  Volume {}: offset {start}, {}",
                i.saturating_add(1),
                human(*size)
            )?;
        }
        let index = if list.len() == 1 {
            0
        } else {
            match self
                .ask("Chọn volume (Enter để huỷ): ")?
                .map(|t| t.parse::<usize>())
            {
                Some(Ok(n)) => n.wrapping_sub(1),
                _ => return Ok(()),
            }
        };
        let Some(&(start, _)) = list.get(index) else {
            writeln!(self.out, "Không có volume đó.")?;
            return Ok(());
        };

        let Job {
            mut protected,
            image_of,
            source_volumes,
            details,
            conditions,
            name,
            recycle,
            reports,
            ..
        } = job;
        for text in &conditions {
            writeln!(self.out, "{text}")?;
        }
        let scanned_at = filetime_now();
        let started = Instant::now();
        writeln!(self.out, "Đang đọc $MFT...")?;
        let loaded = Volume::open(source, start).and_then(|volume| {
            let catalog = Catalog::scan(&volume);
            let bitmap = Bitmap::load(&volume, &catalog)?;
            Ok((volume, catalog, bitmap))
        });
        let (volume, catalog, bitmap) = match loaded {
            Ok(v) => v,
            Err(e) => {
                writeln!(self.out, "Không đọc được volume NTFS: {e}")?;
                return Ok(());
            }
        };
        let mut found: Vec<Found> = if recycle {
            fz_recycle_bin::scan(&volume, &catalog, &bitmap)
                .into_iter()
                .map(|i| Found {
                    status: i.status,
                    place: if i.deleted {
                        "đã xoá khỏi thùng rác"
                    } else {
                        "còn trong thùng rác"
                    },
                    path: i.original_path.unwrap_or_else(|| "?".into()),
                    size: i.info.as_ref().map(|x| x.size),
                    content_record: i.content_record,
                    evidence: i.evidence,
                    deleted_at: i.info.as_ref().map(|x| x.deleted),
                    note: i.note,
                })
                .collect()
        } else {
            fz_metadata_recovery::scan(&volume, &catalog, &bitmap)
                .into_iter()
                .map(|f| Found {
                    status: f.status,
                    place: "đã xoá",
                    path: f.path,
                    size: f.size,
                    content_record: f.content_record,
                    evidence: f.evidence,
                    deleted_at: f.deleted_at,
                    note: f.note,
                })
                .collect()
        };
        let seconds = started.elapsed().as_secs_f64();
        writeln!(
            self.out,
            "\nTìm thấy {} mục trong {seconds:.1} s:",
            found.len()
        )?;
        for f in found.iter().take(SHOWN) {
            writeln!(
                self.out,
                "  {:<12} {:>10}  {}  ({})",
                format!("{:?}", f.status),
                f.size.map_or("?".into(), human),
                f.path,
                f.place
            )?;
        }
        if found.len() > SHOWN {
            writeln!(
                self.out,
                "  ... còn {} mục; danh sách đầy đủ nằm trong báo cáo.",
                found.len().saturating_sub(SHOWN)
            )?;
        }
        let mut summary = vec![format!("Volume tại offset {start}")];
        summary.extend(conditions);
        summary.push(format!("Tìm thấy {} mục, {seconds:.1} s", found.len()));
        if bitmap.unreadable() > 0 {
            summary.push(format!(
                "CẢNH BÁO: {} byte của $Bitmap không đọc được; các cluster đó coi như đang dùng",
                bitmap.unreadable()
            ));
        }
        if volume.mft_truncated {
            summary.push("CẢNH BÁO: chỉ quét được một phần $MFT".into());
        }
        if catalog.bad_records > 0 {
            summary.push(format!("{} MFT record hỏng", catalog.bad_records));
        }

        let mut outcomes: Vec<Outcome> = found.iter().map(|_| Outcome::default()).collect();
        // Đĩa gốc có thể vừa được cắm lại trong lúc quét.
        if let Some(serial) = &image_of {
            if let Ok(list) = self.host.drives() {
                protected.extend(
                    list.iter()
                        .filter(|d| &d.identity == serial)
                        .map(|d| d.number),
                );
            }
        }
        if !found.is_empty() {
            writeln!(
                self.out,
                "\nMuốn lưu file: gõ đường dẫn một thư mục mới trên ĐĨA KHÁC (USB, ổ gắn ngoài), ví dụ F:\\cuu."
            )?;
            if !source_volumes.is_empty() {
                writeln!(
                    self.out,
                    "Các ổ sau nằm trên đĩa nguồn nên không dùng được: {source_volumes}"
                )?;
            }
            if let Some(output) = self.output_folder(&protected)? {
                self.write_out(
                    (&volume, &catalog),
                    &mut found,
                    &protected,
                    &output,
                    &mut outcomes,
                    &mut summary,
                )?;
            }
        }
        let mut list_text = String::from(
            "Trạng thái\tKích thước\tĐường dẫn gốc\tVị trí\tKết quả nội dung\tSố đoạn\tXoá trước lúc quét\tGhi chú\n",
        );
        for (f, o) in found.iter().zip(&outcomes) {
            // Thời điểm xoá có từ $I của Thùng rác, hoặc từ $UsnJrnl.
            let elapsed = f.deleted_at.map_or("?".into(), |t| {
                format!("{} phút", scanned_at.saturating_sub(t) / 600_000_000)
            });
            list_text.push_str(&format!(
                "{:?}\t{}\t{}\t{}\t{}\t{}\t{elapsed}\t{}\n",
                f.status,
                f.size.map_or("?".into(), |s| s.to_string()),
                f.path,
                f.place,
                o.class(),
                o.fragments,
                f.note
            ));
        }
        if !present() {
            summary.push("CẢNH BÁO: thiết bị bị tháo hoặc mất kết nối trong lúc chạy".into());
            writeln!(self.out, "{}", summary.last().map_or("", String::as_str))?;
        }

        let (stamp, when) = timestamp();
        let report = format!(
            "FZ STORAGE TEST {}\nThời điểm (UTC): {when}\nBài kiểm tra: {}\n\n{}\n\n{}\n\n{list_text}",
            env!("CARGO_PKG_VERSION"),
            if recycle { "Phục hồi Thùng rác" } else { "Phục hồi file đã xoá" },
            details,
            summary.join("\n"),
        );
        if let Err(reason) = self.check_outputs(&reports, &protected) {
            writeln!(self.out, "KHÔNG ghi báo cáo: {reason}")?;
            return Ok(());
        }
        match save(&reports, &format!("{stamp}-{name}"), &report) {
            Ok(path) => writeln!(self.out, "Báo cáo: {}", path.display())?,
            Err(e) => writeln!(self.out, "Không ghi được báo cáo: {e}")?,
        }
        Ok(())
    }

    /// Thư mục lưu file cứu được: phải nằm ngoài đĩa nguồn, và mới hoặc trống
    /// (junction có sẵn bên trong không thể dẫn file về đĩa nguồn).
    fn output_folder(&mut self, sources: &[u32]) -> io::Result<Option<PathBuf>> {
        loop {
            let Some(text) =
                self.ask("\nThư mục lưu file cứu được, trên đĩa KHÁC (Enter = không lưu): ")?
            else {
                return Ok(None);
            };
            let path = PathBuf::from(text.trim_matches('"'));
            if text.is_empty() {
                return Ok(None);
            }
            if !path.is_absolute() {
                writeln!(self.out, "Hãy nhập đường dẫn đầy đủ, ví dụ D:\\ketqua")?;
            } else if let Err(reason) = self.check_outputs(&path, sources) {
                writeln!(self.out, "Từ chối: {reason}")?;
            } else if path.exists() && fs::read_dir(&path).map_or(true, |mut d| d.next().is_some())
            {
                writeln!(self.out, "Thư mục phải mới hoặc đang trống.")?;
            } else {
                return Ok(Some(path));
            }
        }
    }

    fn write_out(
        &mut self,
        (volume, catalog): (&Volume, &Catalog),
        found: &mut [Found],
        protected: &[u32],
        output: &Path,
        outcomes: &mut [Outcome],
        summary: &mut Vec<String>,
    ) -> io::Result<()> {
        let mut report = match Report::create(output) {
            Ok(r) => r,
            Err(e) => {
                writeln!(self.out, "Không tạo được thư mục lưu: {e}")?;
                return Ok(());
            }
        };
        // Kiểm lại sau khi thư mục đã tồn tại thật.
        if let Err(reason) = self.check_outputs(output, protected) {
            writeln!(self.out, "Từ chối: {reason}")?;
            return Ok(());
        }
        let (mut written, mut zeroed, mut failed) = (0u64, 0u64, 0u64);
        let total = found.len();
        for (i, (f, outcome)) in found.iter_mut().zip(outcomes.iter_mut()).enumerate() {
            if self.host.cancelled() {
                summary.push("Người dùng dừng khi đang ghi (Ctrl+C)".into());
                break;
            }
            let target = Target {
                status: f.status,
                content_record: f.content_record,
                original_path: (f.path != "?").then_some(f.path.as_str()),
                evidence: f.evidence,
            };
            let result = fz_recovery::write_file(volume, catalog, &target, output);
            let mut note = f.note.to_string();
            let done = match result {
                Ok(done) => done,
                Err(e) => {
                    let text = e.to_string();
                    if text.contains(fz_recovery::NOTHING_READ) {
                        f.status = Status::MetadataOnly;
                    }
                    failed = failed.saturating_add(1);
                    note = format!("{note}; lỗi ghi: {text}");
                    None
                }
            };
            outcome.tried = true;
            outcome.fragments = f
                .content_record
                .and_then(|r| catalog.data(volume, r).ok().flatten())
                .map_or(0, |d| match d {
                    Data::Mapped { runs, .. } => runs.iter().filter(|r| r.lcn.is_some()).count(),
                    Data::Resident(_) => 0,
                });
            if let Some(w) = &done {
                f.status = w.status.unwrap_or(f.status);
                if w.misplaced {
                    note = format!("{note}; không chuyển được sang thư mục đúng trạng thái");
                }
                if !w.lost.is_empty() {
                    failed = failed.saturating_add(1);
                    note = format!("{note}; có vùng không đọc được, đã ghi 0");
                }
            }
            outcome.written = done;
            if let Some(w) = &outcome.written {
                written = written.saturating_add(1);
                if w.all_zero && w.lost.is_empty() {
                    zeroed = zeroed.saturating_add(1);
                }
                note = format!("{note}; {}", outcome.class());
            }
            let times = f
                .content_record
                .and_then(|r| catalog.entries.get(&r))
                .and_then(|e| e.times);
            if let Err(e) = report.add(
                f.status,
                f.evidence,
                &f.path,
                outcome.written.as_ref(),
                times,
                f.deleted_at,
                &note,
            ) {
                writeln!(self.out, "Không ghi được fz-report.csv: {e}")?;
                break;
            }
            write!(self.out, "\r  đang ghi {}/{}", i.saturating_add(1), total)?;
            self.out.flush()?;
        }
        writeln!(self.out)?;
        summary.push(format!(
            "Đã ghi {written} file vào {}; {zeroed} file toàn số 0; {failed} lỗi ghi",
            output.display()
        ));
        writeln!(self.out, "{}", summary.last().map_or("", String::as_str))?;
        if zeroed > 0 {
            writeln!(
                self.out,
                "File toàn số 0 thường là do SSD đã TRIM vùng đó: dữ liệu không còn đọc được."
            )?;
        }
        self.score(found, outcomes, summary)?;
        // Danh sách in trước đó là đánh giá sơ bộ; báo cáo dùng trạng thái sau khi đọc.
        let count = |test: &dyn Fn(&Written) -> bool| {
            outcomes
                .iter()
                .filter(|o| o.written.as_ref().is_some_and(test))
                .count()
        };
        summary.push(format!(
            "Metadata tìm được: {} mục, trong đó còn tên: {}. Ghi ra được nội dung: {}; trong đó toàn số 0: {}, \
             có một phần khối toàn số 0: {} (có thể là số 0 vốn có trong file)",
            found.len(),
            found
                .iter()
                .filter(|f| f.path != "?" && !f.path.starts_with("$Orphan\\record-"))
                .count(),
            count(&|_| true),
            count(&|w| w.all_zero && w.lost.is_empty()),
            count(&|w| w.lost.is_empty() && !w.all_zero && w.zero_blocks > 0),
        ));
        writeln!(self.out, "{}", summary.last().map_or("", String::as_str))?;
        Ok(())
    }

    /// So mã băm với bản gốc người dùng giữ ở nơi khác.
    fn score(
        &mut self,
        found: &[Found],
        outcomes: &mut [Outcome],
        summary: &mut Vec<String>,
    ) -> io::Result<()> {
        let Some(text) = self.ask("Thư mục bản gốc để chấm điểm (Enter = bỏ qua): ")?
        else {
            return Ok(());
        };
        if text.is_empty() {
            return Ok(());
        }
        let root = PathBuf::from(text.trim_matches('"'));
        let originals = files_under(&root);
        if originals.is_empty() {
            writeln!(self.out, "Không có file nào trong thư mục đó.")?;
            return Ok(());
        }
        // mã băm -> (tên file cứu được, đường dẫn gốc đã phục hồi)
        let mut got: HashMap<&str, Vec<(String, &str)>> = HashMap::new();
        for (f, o) in found.iter().zip(outcomes.iter()) {
            if let Some(w) = &o.written {
                let name = w.path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                got.entry(&w.sha256)
                    .or_default()
                    .push((name.to_lowercase(), &f.path));
            }
        }
        let (mut content, mut name, mut path_ok) = (0usize, 0usize, 0usize);
        let mut missing = Vec::new();
        let mut known = HashSet::new();
        for path in &originals {
            let hash = file_hash(path);
            let file = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_lowercase();
            let relative = path
                .strip_prefix(&root)
                .ok()
                .and_then(|p| p.to_str())
                .unwrap_or(&file);
            match hash.as_deref().and_then(|h| got.get(h)) {
                Some(copies) => {
                    content = content.saturating_add(1);
                    if copies.iter().any(|c| c.0 == file) {
                        name = name.saturating_add(1);
                    }
                    if copies.iter().any(|c| same_path(c.1, relative)) {
                        path_ok = path_ok.saturating_add(1);
                    }
                }
                None => missing.push(path.display().to_string()),
            }
            known.extend(hash);
        }
        for o in outcomes.iter_mut() {
            o.matches_original = o.written.as_ref().map(|w| known.contains(&w.sha256));
        }
        let fragmented = |ok: bool| {
            outcomes
                .iter()
                .filter(|o| o.fragments > 1 && (!ok || o.matches_original == Some(true)))
                .count()
        };
        let total = originals.len();
        summary.push(format!(
            "Chấm điểm theo {total} file gốc: đúng nội dung {content}/{total}, đúng cả tên {name}/{total}, đúng cả đường dẫn {path_ok}/{total}"
        ));
        writeln!(self.out, "{}", summary.last().map_or("", String::as_str))?;
        summary.push(format!(
            "File phân mảnh đã xử lý: {}, khớp bản gốc: {}",
            fragmented(false),
            fragmented(true)
        ));
        writeln!(self.out, "{}", summary.last().map_or("", String::as_str))?;
        for path in missing.iter().take(10) {
            writeln!(self.out, "  chưa cứu được: {path}")?;
        }
        summary.extend(missing.iter().map(|m| format!("Chưa cứu được: {m}")));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_content_and_paths() {
        let written = |all_zero, zero_blocks| Written {
            path: PathBuf::new(),
            size: 8192,
            sha256: String::new(),
            all_zero,
            blocks: 2,
            zero_blocks,
            status: None,
            content: Default::default(),
            lost: Vec::new(),
            misplaced: false,
        };
        let mut o = Outcome::default();
        assert_eq!(o.class(), "chưa đọc nội dung");
        o.tried = true;
        assert_eq!(o.class(), "chỉ còn metadata");
        o.written = Some(written(true, 2));
        assert!(o.class().contains("nghi đã TRIM"));
        o.written = Some(written(false, 1));
        assert!(o.class().contains("1/2"));
        let mut unread = written(true, 2);
        unread.lost = vec![(0, 512)];
        o.written = Some(unread);
        assert!(o.class().contains("không đọc được"));
        o.matches_original = Some(true);
        assert!(o.class().contains("khớp SHA-256"));
        assert!(same_path("T:\\Dự án\\a.txt", "Dự án/a.txt"));
        assert!(!same_path("$Orphan\\a.txt", "Dự án\\a.txt"));
        assert!(!same_path("T:\\xa.txt", "a.txt"));
    }
}
