//! Ghi kết quả ra thư mục đích. Không bao giờ ghi đè file có sẵn.

use std::fs::{self, File, FileTimes};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fz_core::{
    filetime_utc, final_status, ContentCheck, Error, Evidence, Result, Status, Times,
    UNIX_EPOCH_FILETIME,
};
use fz_integrity::Sha256;
use fz_ntfs::catalog::Catalog;
use fz_ntfs::volume::{Data, Volume};
use fz_storage::ImageReader;

/// Tên thư mục theo mức tin cậy; `None` nghĩa là không có gì đáng ghi ra.
fn bucket(status: Status) -> Option<&'static str> {
    match status {
        Status::Complete => Some("complete"),
        Status::Partial => Some("partial"),
        Status::Unverified => Some("unverified"),
        Status::ContentOnly => Some("content_only"),
        Status::Corrupted => Some("corrupted"),
        Status::MetadataOnly => None,
    }
}

/// Đường dẫn từ đĩa là dữ liệu không tin cậy: không được thoát khỏi thư mục đích.
pub fn safe_components(path: &str) -> Vec<String> {
    path.split(['\\', '/'])
        .filter(|p| !p.is_empty() && *p != "." && *p != "..")
        .map(safe_name)
        .collect()
}

fn safe_name(part: &str) -> String {
    let mut name: String = part
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    name = shorten(&name);
    // Windows bỏ dấu chấm/khoảng trắng cuối và giữ riêng tên thiết bị.
    if name.ends_with(['.', ' ']) {
        name.push('_');
    }
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.ends_with(|c: char| c.is_ascii_digit()));
    if device {
        name.insert(0, '_');
    }
    name
}

/// Chừa chỗ cho tiền tố "~n " và hậu tố ".fz-incomplete" trong giới hạn 255.
const MAX_NAME: usize = 235;

/// Độ dài theo đơn vị mà hệ thống đích giới hạn: UTF-16 trên Windows, byte ở nơi khác.
fn name_units(c: char) -> usize {
    if cfg!(windows) {
        c.len_utf16()
    } else {
        c.len_utf8()
    }
}

/// Cắt tên quá dài, giữ lại phần mở rộng.
fn shorten(name: &str) -> String {
    let units = |s: &str| s.chars().map(name_units).sum::<usize>();
    if units(name) <= MAX_NAME {
        return name.to_string();
    }
    let ext = name
        .rfind('.')
        .and_then(|at| name.get(at..))
        .filter(|e| units(e) <= 32)
        .unwrap_or("");
    let stem = name.strip_suffix(ext).unwrap_or(name);
    let mut room = MAX_NAME.saturating_sub(units(ext));
    let mut short: String = stem
        .chars()
        .take_while(|&c| match room.checked_sub(name_units(c)) {
            Some(left) => {
                room = left;
                true
            }
            None => false,
        })
        .collect();
    short.push_str(ext);
    short
}

/// Tạo file mới; nếu trùng tên thì thêm "~n" vào trước.
fn create_unique(dir: &Path, name: &str) -> Result<(PathBuf, File)> {
    for n in 0..1000u32 {
        let candidate = if n == 0 {
            dir.join(name)
        } else {
            dir.join(format!("~{n} {name}"))
        };
        match File::options()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    Err(Error::Invalid("quá nhiều file trùng tên"))
}

/// Một file cần ghi ra.
pub struct Target<'a> {
    pub status: Status,
    pub content_record: Option<u64>,
    pub original_path: Option<&'a str>,
    pub evidence: Evidence,
}

/// Một file đã ghi ra, kèm SHA-256 của đúng những byte đã ghi.
#[derive(Debug)]
pub struct Written {
    pub path: PathBuf,
    pub size: u64,
    pub sha256: String,
    /// File khác rỗng nhưng mọi byte là 0: thường là dữ liệu đã bị TRIM hoặc ghi đè.
    pub all_zero: bool,
    /// Số khối 4 KiB của file, và số khối trong đó toàn số 0.
    pub blocks: u64,
    pub zero_blocks: u64,
    /// Trạng thái sau khi đọc; `None` với file không qua đánh giá (carving).
    pub status: Option<Status>,
    pub content: ContentCheck,
    /// Khoảng (offset, độ dài) không đọc được, đã ghi 0 trong file.
    pub lost: Vec<(u64, u64)>,
    /// Không chuyển được sang thư mục đúng trạng thái: file vẫn ở thư mục cũ.
    pub misplaced: bool,
}

struct Hashing<W> {
    inner: W,
    hash: Sha256,
    size: u64,
    nonzero: bool,
    /// Số byte đã có trong khối 4 KiB hiện tại, và khối đó đã có byte khác 0 chưa.
    fill: usize,
    block_nonzero: bool,
    blocks: u64,
    zero_blocks: u64,
}

const BLOCK: usize = 4096;

impl<W> Hashing<W> {
    fn end_block(&mut self) {
        self.blocks = self.blocks.saturating_add(1);
        if !self.block_nonzero {
            self.zero_blocks = self.zero_blocks.saturating_add(1);
        }
        self.fill = 0;
        self.block_nonzero = false;
    }
}

impl<W: Write> Write for Hashing<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        let written = buf.get(..n).unwrap_or(buf);
        self.hash.update(written);
        let mut rest = written;
        while !rest.is_empty() {
            let take = BLOCK.saturating_sub(self.fill).min(rest.len());
            let (head, tail) = rest.split_at(take);
            if head.iter().any(|&b| b != 0) {
                self.block_nonzero = true;
                self.nonzero = true;
            }
            self.fill = self.fill.saturating_add(take);
            if self.fill == BLOCK {
                self.end_block();
            }
            rest = tail;
        }
        self.size = self.size.saturating_add(n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Tạo file mới dưới `root` (không ghi đè) và để `fill` ghi nội dung.
pub fn write_new(
    root: &Path,
    path: &str,
    fill: impl FnOnce(&mut dyn Write) -> Result<()>,
) -> Result<Written> {
    let mut parts = safe_components(path);
    let Some(name) = parts.pop() else {
        return Err(Error::Invalid("đường dẫn rỗng"));
    };
    let mut dir = root.to_path_buf();
    dir.extend(parts);
    fs::create_dir_all(&dir)?;
    let (path, file) = create_unique(&dir, &name)?;
    let mut out = Hashing {
        inner: file,
        hash: Sha256::new(),
        size: 0,
        nonzero: false,
        fill: 0,
        block_nonzero: false,
        blocks: 0,
        zero_blocks: 0,
    };
    let filled = fill(&mut out).and_then(|()| Ok(out.flush()?));
    if let Err(e) = filled {
        // Giữ lại phần đã đọc được, nhưng không để nó trông như một file khôi phục xong.
        drop(out.inner);
        mark_incomplete(&path);
        return Err(e);
    }
    if out.fill > 0 {
        out.end_block();
    }
    Ok(Written {
        blocks: out.blocks,
        zero_blocks: out.zero_blocks,
        path,
        size: out.size,
        all_zero: out.size > 0 && !out.nonzero,
        sha256: out.hash.finish_hex(),
        status: None,
        content: ContentCheck::NotChecked,
        lost: Vec::new(),
        misplaced: false,
    })
}

fn mark_incomplete(path: &Path) {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    let target = (0..1000u32)
        .map(|n| match n {
            0 => path.with_file_name(format!("{name}.fz-incomplete")),
            _ => path.with_file_name(format!("~{n} {name}.fz-incomplete")),
        })
        .find(|p| !p.exists());
    // Không đổi tên được thì xoá file dở do chính lần chạy này tạo ra.
    if target.is_none_or(|t| fs::rename(path, t).is_err()) {
        let _ = fs::remove_file(path);
    }
}

fn system_time(filetime: u64) -> Option<SystemTime> {
    let ticks = filetime.checked_sub(UNIX_EPOCH_FILETIME)?;
    let since = Duration::new(
        ticks / 10_000_000,
        u32::try_from(ticks % 10_000_000).ok()?.checked_mul(100)?,
    );
    UNIX_EPOCH.checked_add(since)
}

/// Gắn lại thời gian gốc cho file vừa ghi. Thời gian tạo chỉ đặt được trên Windows.
/// Lỗi ở đây không làm hỏng nội dung nên được bỏ qua.
pub fn restore_times(path: &Path, times: Times) {
    let Some(modified) = system_time(times.modified) else {
        return;
    };
    let stamp = FileTimes::new().set_modified(modified);
    #[cfg(windows)]
    let stamp = match system_time(times.created) {
        Some(created) => std::os::windows::fs::FileTimesExt::set_created(stamp, created),
        None => stamp,
    };
    if let Ok(file) = File::options().write(true).open(path) {
        let _ = file.set_times(stamp);
    }
}

/// Báo cáo CSV của một lần khôi phục, đặt ở gốc thư mục đích.
pub struct Report(File);

/// Ô CSV. Tên file là dữ liệu không tin cậy: chặn bảng tính hiểu thành công thức.
fn cell(text: &str) -> String {
    let guard = if text.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        "'"
    } else {
        ""
    };
    format!("\"{guard}{}\"", text.replace('"', "\"\""))
}

impl Report {
    pub fn create(out: &Path) -> Result<Self> {
        fs::create_dir_all(out)?;
        let (_, mut file) = create_unique(out, "fz-report.csv")?;
        // BOM để Excel đọc đúng UTF-8.
        file.write_all("\u{FEFF}status,original_path,size,sha256,written_to,created_utc,modified_utc,deleted_utc,note,metadata,name_path,mapping,allocation,content_check,unread_ranges\r\n".as_bytes())?;
        Ok(Self(file))
    }

    /// Ghi một dòng, kể cả cho mục không khôi phục được.
    #[allow(clippy::too_many_arguments)]
    pub fn add(
        &mut self,
        status: Status,
        evidence: Evidence,
        original: &str,
        written: Option<&Written>,
        times: Option<Times>,
        deleted: Option<u64>,
        note: &str,
    ) -> Result<()> {
        let row = [
            cell(&format!("{status:?}")),
            cell(original),
            cell(&written.map_or(String::new(), |w| w.size.to_string())),
            cell(written.map_or("", |w| &w.sha256)),
            cell(&written.map_or(String::new(), |w| w.path.display().to_string())),
            cell(&times.map_or(String::new(), |t| filetime_utc(t.created))),
            cell(&times.map_or(String::new(), |t| filetime_utc(t.modified))),
            cell(&deleted.map_or(String::new(), filetime_utc)),
            cell(note),
            cell(&format!("{:?}", evidence.metadata)),
            cell(&format!("{:?}", evidence.path)),
            cell(&format!("{:?}", evidence.mapping)),
            cell(&format!("{:?}", evidence.allocation)),
            cell(&written.map_or(String::new(), |w| format!("{:?}", w.content))),
            cell(&written.map_or(String::new(), |w| {
                let ranges: Vec<String> = w
                    .lost
                    .iter()
                    .map(|(at, len)| format!("{at}+{len}"))
                    .collect();
                ranges.join(";")
            })),
        ]
        .join(",");
        self.0.write_all(format!("{row}\r\n").as_bytes())?;
        Ok(())
    }
}

/// Lỗi khi không đọc được byte nào: mục đó là `MetadataOnly`.
pub const NOTHING_READ: &str = "không đọc được byte nào của file";

/// Trả về `None` nếu mục này không có nội dung để ghi.
pub fn write_file(
    volume: &Volume,
    catalog: &Catalog,
    target: &Target,
    out: &Path,
) -> Result<Option<Written>> {
    let Some(record) = target.content_record else {
        return Ok(None);
    };
    if bucket(target.status).is_none() {
        return Ok(None);
    }
    let Some(data) = catalog.data(volume, record)? else {
        return Ok(None);
    };
    let fallback = format!("record-{record}");
    let times = catalog.entries.get(&record).and_then(|e| e.times);
    write_mapped(
        volume,
        &data,
        (target.status, target.evidence),
        target.original_path.unwrap_or(&fallback),
        times,
        out,
    )
}

/// Ghi dữ liệu đã định vị được, kiểm nội dung, rồi đặt file vào thư mục theo trạng
/// thái cuối cùng. `assessment` là đánh giá từ metadata.
pub fn write_mapped(
    volume: &Volume,
    data: &Data,
    assessment: (Status, Evidence),
    path: &str,
    times: Option<Times>,
    out: &Path,
) -> Result<Option<Written>> {
    let (preliminary, evidence) = assessment;
    let Some(folder) = bucket(preliminary) else {
        return Ok(None);
    };
    let root = out.join(folder);
    let mut lost = Vec::new();
    let mut written = write_new(&root, path, |file| {
        lost = volume.copy_data_lossy(data, file)?;
        Ok(())
    })?;
    let missing = lost.iter().fold(0u64, |sum, r| sum.saturating_add(r.1));
    if missing > 0 && missing >= written.size {
        // File toàn số 0 do không đọc được gì thì không phải kết quả.
        fs::remove_file(&written.path)?;
        return Err(Error::Invalid(NOTHING_READ));
    }
    // Có lỗi đọc thì checksum sai là đương nhiên, không dùng làm bằng chứng.
    if lost.is_empty() {
        written.content = check_content(&written.path, path);
    }
    let status = final_status(preliminary, evidence, !lost.is_empty(), written.content);
    written.lost = lost;
    written.status = Some(status);
    if let Some(folder_now) = bucket(status).filter(|f| *f != folder) {
        // Chuyển lỗi vẫn phải giữ trạng thái đúng, không quay về đánh giá sơ bộ.
        match move_to(&written.path, &root, &out.join(folder_now)) {
            Ok(path) => written.path = path,
            Err(_) => written.misplaced = true,
        }
    }
    if let Some(times) = times {
        restore_times(&written.path, times);
    }
    Ok(Some(written))
}

fn check_content(written: &Path, original: &str) -> ContentCheck {
    let extension = original.rsplit_once('.').map_or("", |(_, e)| e);
    ImageReader::open(written).map_or(ContentCheck::NotChecked, |r| {
        fz_carving::check(&r, extension)
    })
}

/// Chuyển file từ thư mục `from` sang `to`, giữ đường dẫn con, không ghi đè.
fn move_to(path: &Path, from: &Path, to: &Path) -> Result<PathBuf> {
    let relative = path
        .strip_prefix(from)
        .map_err(|_| Error::Invalid("đường dẫn kết quả"))?;
    let dir = relative
        .parent()
        .map_or_else(|| to.to_path_buf(), |p| to.join(p));
    fs::create_dir_all(&dir)?;
    let name = relative
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(Error::Invalid("đường dẫn kết quả"))?;
    let (target, placeholder) = create_unique(&dir, name)?;
    drop(placeholder);
    // Chỉ thay file rỗng vừa tự tạo để giữ chỗ.
    fs::rename(path, &target)?;
    // Dọn thư mục rỗng còn lại; thư mục còn file thì `remove_dir` từ chối.
    let mut old = path.parent();
    while let Some(dir) = old.filter(|d| d.starts_with(from)) {
        if fs::remove_dir(dir).is_err() {
            break;
        }
        old = dir.parent();
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_move_keeps_the_final_status() {
        use fz_ntfs::boot::BootSector;
        use fz_storage::StorageReader;

        struct Nothing;
        impl StorageReader for Nothing {
            fn len(&self) -> u64 {
                1 << 20
            }
            fn read_at(&self, _: u64, _: &mut [u8]) -> Result<usize> {
                Err(Error::Invalid("không dùng"))
            }
        }
        let boot = BootSector {
            bytes_per_sector: 512,
            cluster_size: 4096,
            total_sectors: 2048,
            mft_lcn: 0,
            mft_mirror_lcn: 0,
            record_size: 1024,
            index_record_size: 4096,
            serial: 0,
        };
        let volume = Volume::without_mft(&Nothing, 0, boot);
        // PNG có chunk IEND sai CRC.
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend(*b"\0\0\0\0IEND\0\0\0\0");
        let dir = std::env::temp_dir().join(format!("fz-move-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        // Một file chiếm chỗ thư mục `corrupted`.
        fs::write(dir.join("corrupted"), b"x").unwrap();
        let written = write_mapped(
            &volume,
            &Data::Resident(png),
            (Status::Complete, Evidence::default()),
            "a.png",
            None,
            &dir,
        )
        .unwrap()
        .unwrap();
        assert!(written.misplaced);
        assert_eq!(written.status, Some(Status::Corrupted));
        assert!(written.path.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn long_names_are_shortened_and_keep_extension() {
        let long = format!("{}.txt", "ệ".repeat(300));
        let name = &safe_components(&long)[0];
        assert!(name.ends_with(".txt"));
        assert!(name.chars().map(name_units).sum::<usize>() <= MAX_NAME);
        let dir = std::env::temp_dir().join(format!("fz-long-{}", std::process::id()));
        let first = write_new(&dir, &long, |w| Ok(w.write_all(b"a")?)).unwrap();
        let second = write_new(&dir, &long, |w| Ok(w.write_all(b"b")?)).unwrap();
        assert_ne!(first.path, second.path);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_write_is_not_left_under_its_real_name() {
        let dir = std::env::temp_dir().join(format!("fz-partial-{}", std::process::id()));
        let result = write_new(&dir, "a.bin", |w| {
            w.write_all(b"half")?;
            Err(Error::Invalid("lỗi đọc nguồn"))
        });
        assert!(result.is_err());
        assert!(!dir.join("a.bin").exists());
        assert_eq!(fs::read(dir.join("a.bin.fz-incomplete")).unwrap(), b"half");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn flags_content_that_is_only_zeros() {
        let dir = std::env::temp_dir().join(format!("fz-zero-{}", std::process::id()));
        let zero = write_new(&dir, "z", |w| Ok(w.write_all(&[0; 9])?)).unwrap();
        let data = write_new(&dir, "d", |w| Ok(w.write_all(&[0, 1])?)).unwrap();
        let empty = write_new(&dir, "e", |_| Ok(())).unwrap();
        assert_eq!(
            (zero.all_zero, data.all_zero, empty.all_zero),
            (true, false, false)
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cannot_escape_output_directory() {
        assert_eq!(
            safe_components("C:\\..\\..\\etc/./passwd"),
            ["C_", "etc", "passwd"]
        );
        assert_eq!(
            safe_components("CON.txt\\a. \\x:y"),
            ["_CON.txt", "a. _", "x_y"]
        );
    }

    #[test]
    fn counts_zero_blocks() {
        let dir = std::env::temp_dir().join(format!("fz-blocks-{}", std::process::id()));
        let written = write_new(&dir, "a", |w| {
            w.write_all(&[1; 100])?;
            w.write_all(&[0; 12188])?;
            Ok(w.write_all(&[0; 10])?)
        })
        .unwrap();
        // Khối 1 có dữ liệu; khối 2, 3 và đuôi 10 byte toàn số 0.
        assert_eq!((written.blocks, written.zero_blocks), (4, 3));
        assert!(!written.all_zero);
        fs::remove_dir_all(dir).unwrap();
    }
}
