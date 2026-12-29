//! Quét NTFS ngay trên thiết bị đang mở chỉ đọc, ghi file cứu được sang đĩa khác.

use std::collections::HashSet;
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use fz_core::{Result as FzResult, Status};
use fz_integrity::Sha256;
use fz_ntfs::catalog::{Bitmap, Catalog};
use fz_ntfs::volume::Volume;
use fz_recovery::{Report, Target, Written};
use fz_storage::{CachedReader, StorageReader};
use fz_windows::{Device, DriveInfo};

use crate::{human, line, save, timestamp, App};

/// Cho `CachedReader` mượn thiết bị.
struct Borrowed<'a>(&'a dyn Device);

impl StorageReader for Borrowed<'_> {
    fn len(&self) -> u64 {
        self.0.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> FzResult<usize> {
        self.0.read_at(offset, buf)
    }
}

struct Found {
    status: Status,
    place: &'static str,
    path: String,
    size: Option<u64>,
    content_record: Option<u64>,
    deleted_at: Option<u64>,
    note: &'static str,
}

fn boot_name(source: &dyn StorageReader, start: u64) -> Option<[u8; 8]> {
    let mut sector = [0u8; 512];
    source.read_exact_at(start, &mut sector).ok()?;
    sector.get(3..11)?.try_into().ok()
}

/// Volume NTFS theo bảng phân vùng hiện tại (hoặc cả đĩa không chia vùng).
fn volumes(source: &dyn StorageReader) -> (Vec<(u64, u64)>, bool) {
    let mut starts: Vec<(u64, u64)> = fz_partition::read_table(source)
        .iter()
        .map(|p| (p.start, p.size))
        .collect();
    starts.push((0, source.len()));
    starts.sort_unstable();
    starts.dedup_by_key(|p| p.0);
    let bitlocker = starts
        .iter()
        .any(|p| boot_name(source, p.0) == Some(*b"-FVE-FS-"));
    starts.retain(|p| boot_name(source, p.0) == Some(*b"NTFS    "));
    (starts, bitlocker)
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
        if let Some(reason) = drive.refusal() {
            writeln!(self.out, "TỪ CHỐI: {reason}.")?;
            return Ok(());
        }
        if drive.offline != Some(true) && !drive.mounts.is_empty() {
            writeln!(
                self.out,
                "Nên đặt đĩa Offline trước (Disk Management) để Windows không ghi đè lên vùng đã xoá.\n\
                 Nếu vẫn để Online, thay đổi mới nhất có thể chưa được ghi xuống đĩa."
            )?;
        }
        writeln!(
            self.out,
            "\n  1. File trong Thùng rác (kể cả đã Empty)\n  2. Mọi file đã xoá"
        )?;
        let recycle = match self.ask("Chọn (Enter = 1): ")?.as_deref() {
            Some("" | "1") => true,
            Some("2") => false,
            _ => {
                writeln!(self.out, "Đã huỷ.")?;
                return Ok(());
            }
        };
        let Some(reports) = self.report_folder(drive.number)? else {
            return Ok(());
        };
        let prompt = format!("Quét {}. Gõ c để bắt đầu: ", line(&drive));
        if !matches!(self.ask(&prompt)?.as_deref(), Some("c" | "C")) {
            writeln!(self.out, "Đã huỷ.")?;
            return Ok(());
        }
        writeln!(self.out, "Đang mở thiết bị...")?;
        let device = match self.host.open(&drive) {
            Ok(d) => d,
            Err(e) => {
                writeln!(self.out, "Lỗi: {e}")?;
                return Ok(());
            }
        };
        let source = CachedReader::new(Borrowed(device.as_ref()));
        let (list, bitlocker) = volumes(&source);
        if bitlocker {
            writeln!(self.out, "Có phân vùng BitLocker: chưa hỗ trợ.")?;
        }
        if list.is_empty() {
            writeln!(
                self.out,
                "Không thấy volume NTFS nào theo bảng phân vùng. (FAT32 và exFAT chưa hỗ trợ; \
                 ổ bị format hay mất phân vùng cần chức năng khác.)"
            )?;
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

        let started = Instant::now();
        writeln!(self.out, "Đang đọc $MFT...")?;
        let loaded = Volume::open(&source, start).and_then(|volume| {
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
        let found: Vec<Found> = if recycle {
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
                    deleted_at: None,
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
        let mut summary = vec![
            format!("Volume tại offset {start}"),
            format!("Tìm thấy {} mục, {seconds:.1} s", found.len()),
        ];
        if catalog.bad_records > 0 {
            summary.push(format!("{} MFT record hỏng", catalog.bad_records));
        }

        let mut list_text = String::new();
        for f in &found {
            list_text.push_str(&format!(
                "{:?}\t{}\t{}\t{}\t{}\n",
                f.status,
                f.size.map_or("?".into(), |s| s.to_string()),
                f.path,
                f.place,
                f.note
            ));
        }

        if !found.is_empty() {
            if let Some(output) = self.output_folder(drive.number)? {
                self.write_out(&volume, &catalog, &found, &drive, &output, &mut summary)?;
            }
        }
        if !device.still_present() {
            summary.push("CẢNH BÁO: thiết bị bị tháo hoặc mất kết nối trong lúc chạy".into());
            writeln!(self.out, "{}", summary.last().map_or("", String::as_str))?;
        }

        let (stamp, when) = timestamp();
        let report = format!(
            "FZ STORAGE TEST {}\nThời điểm (UTC): {when}\nBài kiểm tra: {}\n\n{}\n\n{}\n\n{list_text}",
            env!("CARGO_PKG_VERSION"),
            if recycle { "Phục hồi Thùng rác" } else { "Phục hồi file đã xoá" },
            crate::details(&drive),
            summary.join("\n"),
        );
        if let Err(reason) = self.host.check_output(&reports, drive.number) {
            writeln!(self.out, "KHÔNG ghi báo cáo: {reason}")?;
            return Ok(());
        }
        match save(
            &reports,
            &format!("{stamp}-disk{}-recover", drive.number),
            &report,
        ) {
            Ok(path) => writeln!(self.out, "Báo cáo: {}", path.display())?,
            Err(e) => writeln!(self.out, "Không ghi được báo cáo: {e}")?,
        }
        Ok(())
    }

    /// Thư mục lưu file cứu được: phải nằm ngoài đĩa nguồn, và mới hoặc trống
    /// (junction có sẵn bên trong không thể dẫn file về đĩa nguồn).
    fn output_folder(&mut self, source: u32) -> io::Result<Option<PathBuf>> {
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
            } else if let Err(reason) = self.host.check_output(&path, source) {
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
        volume: &Volume,
        catalog: &Catalog,
        found: &[Found],
        drive: &DriveInfo,
        output: &Path,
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
        if let Err(reason) = self.host.check_output(output, drive.number) {
            writeln!(self.out, "Từ chối: {reason}")?;
            return Ok(());
        }
        let (mut written, mut zeroed, mut failed) = (0u64, 0u64, 0u64);
        let mut files: Vec<Written> = Vec::new();
        for (i, f) in found.iter().enumerate() {
            if self.host.cancelled() {
                summary.push("Người dùng dừng khi đang ghi (Ctrl+C)".into());
                break;
            }
            let target = Target {
                status: f.status,
                content_record: f.content_record,
                original_path: (f.path != "?").then_some(f.path.as_str()),
            };
            let result = fz_recovery::write_file(volume, catalog, &target, output);
            let mut note = f.note.to_string();
            let done = match result {
                Ok(done) => done,
                Err(e) => {
                    failed = failed.saturating_add(1);
                    note = format!("{note}; lỗi ghi: {e}");
                    None
                }
            };
            if let Some(w) = &done {
                written = written.saturating_add(1);
                if w.all_zero {
                    zeroed = zeroed.saturating_add(1);
                    note.push_str("; nội dung toàn số 0");
                }
            }
            let times = f
                .content_record
                .and_then(|r| catalog.entries.get(&r))
                .and_then(|e| e.times);
            if let Err(e) = report.add(f.status, &f.path, done.as_ref(), times, f.deleted_at, &note)
            {
                writeln!(self.out, "Không ghi được fz-report.csv: {e}")?;
                break;
            }
            files.extend(done);
            write!(
                self.out,
                "\r  đang ghi {}/{}",
                i.saturating_add(1),
                found.len()
            )?;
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
        self.score(&files, summary)
    }

    /// So mã băm với bản gốc người dùng giữ ở nơi khác.
    fn score(&mut self, got: &[Written], summary: &mut Vec<String>) -> io::Result<()> {
        let Some(text) = self.ask("Thư mục bản gốc để chấm điểm (Enter = bỏ qua): ")?
        else {
            return Ok(());
        };
        if text.is_empty() {
            return Ok(());
        }
        let originals = files_under(Path::new(text.trim_matches('"')));
        if originals.is_empty() {
            writeln!(self.out, "Không có file nào trong thư mục đó.")?;
            return Ok(());
        }
        let hashes: HashSet<&str> = got.iter().map(|w| w.sha256.as_str()).collect();
        let named: HashSet<(String, &str)> = got
            .iter()
            .filter_map(|w| {
                Some((
                    w.path.file_name()?.to_str()?.to_lowercase(),
                    w.sha256.as_str(),
                ))
            })
            .collect();
        let (mut content, mut name) = (0usize, 0usize);
        let mut missing = Vec::new();
        for path in &originals {
            let hash = file_hash(path);
            let file = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_lowercase();
            match hash.as_deref() {
                Some(h) if hashes.contains(h) => {
                    content = content.saturating_add(1);
                    if named.contains(&(file, h)) {
                        name = name.saturating_add(1);
                    }
                }
                _ => missing.push(path.display().to_string()),
            }
        }
        let total = originals.len();
        summary.push(format!(
            "Chấm điểm theo {total} file gốc: đúng nội dung {content}/{total}, đúng cả tên {name}/{total}"
        ));
        writeln!(self.out, "{}", summary.last().map_or("", String::as_str))?;
        for path in missing.iter().take(10) {
            writeln!(self.out, "  chưa cứu được: {path}")?;
        }
        summary.extend(missing.iter().map(|m| format!("Chưa cứu được: {m}")));
        Ok(())
    }
}
