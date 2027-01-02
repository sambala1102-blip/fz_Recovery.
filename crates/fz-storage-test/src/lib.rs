//! Menu kiểm tra thiết bị. Mọi thứ cần hệ điều hành đi qua `Host`, nên toàn bộ
//! menu chạy thử được bằng thiết bị giả.

mod checks;
mod imaging;
mod recover;

use std::fs;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use fz_windows::{DriveInfo, Host};

pub use checks::Outcome;

pub struct App<'a, R, W> {
    host: &'a dyn Host,
    input: R,
    out: W,
    reports: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Test {
    Open,
    Sectors,
    Random,
    Sequential,
    Full,
    Hash,
    Compare,
}

impl Test {
    fn title(self) -> &'static str {
        match self {
            Self::Open => "Mở thiết bị chỉ đọc",
            Self::Sectors => "Đọc thử sector chọn trước",
            Self::Random => "Đọc ngẫu nhiên và ranh giới",
            Self::Sequential => "Đọc tuần tự",
            Self::Full => "Đọc toàn bộ thiết bị",
            Self::Hash => "SHA-256 toàn bộ thiết bị",
            Self::Compare => "So sánh với file image",
        }
    }
}

const MENU: &str = "
================ FZ STORAGE TEST ================
 [1]  Liệt kê thiết bị lưu trữ vật lý
 [2]  Xem chi tiết một thiết bị
 [3]  Kiểm tra mở thiết bị chỉ đọc
 [4]  Đọc thử các sector được chọn
 [5]  Kiểm tra đọc ngẫu nhiên
 [6]  Kiểm tra đọc tuần tự
 [7]  Kiểm tra đọc toàn bộ thiết bị
 [8]  Tính SHA-256 toàn bộ thiết bị
 [9]  So sánh file image với thiết bị (ImageReader và PhysicalDriveReader)
 [10] Xem lịch sử và kết quả kiểm thử
 [11] TÌM VÀ PHỤC HỒI FILE ĐÃ XOÁ trên thiết bị NTFS
 [12] TẠO ẢNH ĐĨA kèm bản đồ sector lỗi (dừng rồi chạy tiếp được)
 [13] Phục hồi file đã xoá từ ảnh đĩa đã tạo
 [0]  Thoát
 Ctrl+C trong lúc đang đọc: dừng và quay lại menu.";

/// Kích thước dễ đọc (hệ 1000, như nhà sản xuất ghi) kèm số byte chính xác.
pub fn human(bytes: u64) -> String {
    let mut value = bytes as f64;
    let mut unit = "B";
    for next in ["KB", "MB", "GB", "TB"] {
        if value < 1000.0 {
            break;
        }
        value /= 1000.0;
        unit = next;
    }
    format!("{value:.1} {unit}")
}

fn line(d: &DriveInfo) -> String {
    let serial = if d.serial.is_empty() {
        "(không có serial)"
    } else {
        &d.serial
    };
    let flag = match d.system {
        Some(true) => "  [ĐĨA HỆ THỐNG]",
        None => "  [không rõ có phải đĩa hệ thống]",
        Some(false) => "",
    };
    format!(
        "Disk {} – {} – {} – {} – {}{flag}",
        d.number,
        d.bus,
        d.model,
        serial,
        human(d.size)
    )
}

fn details(d: &DriveInfo) -> String {
    let yes_no = |v: Option<bool>| match v {
        Some(true) => "có",
        Some(false) => "không",
        None => "không truy vấn được",
    };
    let status = match d.offline {
        Some(true) => "Offline",
        Some(false) => "Online",
        None => "không truy vấn được",
    };
    let mounts = if d.mounts.is_empty() {
        "không có".to_string()
    } else {
        d.mounts.join("; ")
    };
    format!(
        "PhysicalDrive: {}\nModel: {}\nSerial: {}\nNhận dạng bằng: {}\nBus: {}\nTháo rời được: {}\n\
         Dung lượng: {} ({} byte)\nSector logic / vật lý: {} / {} byte\n\
         Trạng thái: {status}\nChỉ đọc (thuộc tính đĩa): {}\nVolume: {mounts}\n\
         Đĩa hệ thống: {}",
        d.number,
        d.model,
        d.serial,
        if d.identity.is_empty() {
            "không có"
        } else {
            &d.identity
        },
        d.bus,
        yes_no(Some(d.removable)),
        human(d.size),
        d.size,
        d.logical_sector,
        d.physical_sector,
        yes_no(d.read_only),
        yes_no(d.system),
    )
}

/// "20261229-185600" từ đồng hồ hệ thống, theo UTC.
fn timestamp() -> (String, String) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let text = fz_core::filetime_utc(
        secs.saturating_mul(10_000_000)
            .saturating_add(fz_core::UNIX_EPOCH_FILETIME),
    );
    let name = text.replace(['-', ':', 'Z'], "").replace('T', "-");
    (name, text)
}

impl<'a, R: BufRead, W: Write> App<'a, R, W> {
    pub fn new(host: &'a dyn Host, input: R, out: W, reports: PathBuf) -> Self {
        Self {
            host,
            input,
            out,
            reports,
        }
    }

    /// `None` khi hết dữ liệu vào.
    fn ask(&mut self, prompt: &str) -> io::Result<Option<String>> {
        loop {
            write!(self.out, "{prompt}")?;
            self.out.flush()?;
            let mut text = String::new();
            let n = self.input.read_line(&mut text)?;
            // Ctrl+C lúc đang chờ gõ: hỏi lại chứ không thoát.
            if self.host.cancelled() {
                self.host.clear_cancel();
                writeln!(self.out)?;
                continue;
            }
            return Ok((n != 0).then(|| text.trim().trim_start_matches('\u{feff}').to_string()));
        }
    }

    pub fn run(&mut self) -> io::Result<()> {
        loop {
            writeln!(self.out, "{MENU}")?;
            let Some(choice) = self.ask("Chọn: ")? else {
                return Ok(());
            };
            self.host.clear_cancel();
            match choice.as_str() {
                "0" => return Ok(()),
                "1" => {
                    self.drives()?;
                }
                "2" => {
                    if let Some(drive) = self.choose()? {
                        writeln!(self.out, "{}", details(&drive))?;
                    }
                }
                "3" => self.test(Test::Open)?,
                "4" => self.test(Test::Sectors)?,
                "5" => self.test(Test::Random)?,
                "6" => self.test(Test::Sequential)?,
                "7" => self.test(Test::Full)?,
                "8" => self.test(Test::Hash)?,
                "9" => self.test(Test::Compare)?,
                "10" => self.history()?,
                "11" => self.recover()?,
                "12" => self.image()?,
                "13" => self.recover_image()?,
                _ => writeln!(self.out, "Lựa chọn không hợp lệ, hãy nhập số từ 0 đến 13.")?,
            }
        }
    }

    fn drives(&mut self) -> io::Result<Vec<DriveInfo>> {
        match self.host.drives() {
            Ok(list) => {
                if list.is_empty() {
                    writeln!(self.out, "Không tìm thấy đĩa nào.")?;
                }
                for d in &list {
                    writeln!(self.out, "  {}", line(d))?;
                }
                Ok(list)
            }
            Err(e) => {
                writeln!(self.out, "Lỗi liệt kê thiết bị: {e}")?;
                Ok(Vec::new())
            }
        }
    }

    fn choose(&mut self) -> io::Result<Option<DriveInfo>> {
        let list = self.drives()?;
        if list.is_empty() {
            return Ok(None);
        }
        let Some(text) = self.ask("Số đĩa (Enter để quay lại): ")? else {
            return Ok(None);
        };
        if text.is_empty() {
            return Ok(None);
        }
        let found = text
            .parse::<u32>()
            .ok()
            .and_then(|n| list.into_iter().find(|d| d.number == n));
        if found.is_none() {
            writeln!(self.out, "Không có đĩa số '{text}'.")?;
        }
        Ok(found)
    }

    /// `None`: không mở. `Some(true)`: đĩa hệ thống, người dùng đã xác nhận riêng.
    pub(crate) fn gate(&mut self, drive: &DriveInfo) -> io::Result<Option<bool>> {
        if let Some(reason) = drive.refusal(true) {
            writeln!(self.out, "TỪ CHỐI: {reason}.")?;
            return Ok(None);
        }
        let Some(warning) = drive.system_warning() else {
            return Ok(Some(false));
        };
        writeln!(
            self.out,
            "CẢNH BÁO: {warning}. FZ chỉ đọc, nhưng Windows đang chạy vẫn ghi liên tục \
             và có thể đè lên dữ liệu đã xoá. File cứu được phải lưu sang đĩa khác."
        )?;
        if matches!(
            self.ask("Gõ HETHONG để tiếp tục: ")?.as_deref(),
            Some("HETHONG" | "hethong")
        ) {
            Ok(Some(true))
        } else {
            writeln!(self.out, "Đã huỷ.")?;
            Ok(None)
        }
    }

    /// Thư mục báo cáo nằm ngoài đĩa nguồn, hỏi lại nếu thư mục hiện tại không đạt.
    fn report_folder(&mut self, sources: &[u32]) -> io::Result<Option<PathBuf>> {
        loop {
            match self.check_outputs(&self.reports, sources) {
                Ok(()) => return Ok(Some(self.reports.clone())),
                Err(reason) => {
                    writeln!(
                        self.out,
                        "Không ghi báo cáo vào {} được: {reason}",
                        self.reports.display()
                    )?;
                }
            }
            match self.ask("Thư mục báo cáo khác (Enter để huỷ): ")? {
                Some(path) if !path.is_empty() => self.reports = PathBuf::from(path),
                _ => return Ok(None),
            }
        }
    }

    /// `dir` phải nằm ngoài mọi đĩa trong `sources`.
    fn check_outputs(&self, dir: &std::path::Path, sources: &[u32]) -> Result<(), String> {
        sources
            .iter()
            .try_for_each(|&disk| self.host.check_output(dir, disk))
    }

    fn test(&mut self, test: Test) -> io::Result<()> {
        let Some(drive) = self.choose()? else {
            return Ok(());
        };
        writeln!(self.out, "\n{}", details(&drive))?;
        let Some(allow_system) = self.gate(&drive)? else {
            return Ok(());
        };
        if drive.offline != Some(true) && !drive.mounts.is_empty() {
            writeln!(
                self.out,
                "Lưu ý: đĩa đang Online và có volume. FZ chỉ đọc, nhưng Windows vẫn có thể tự ghi lên đĩa."
            )?;
        }
        let Some(plan) = self.plan(test, &drive)? else {
            return Ok(());
        };
        let Some(folder) = self.report_folder(&[drive.number])? else {
            return Ok(());
        };
        let prompt = format!("{} – {}. Gõ c để bắt đầu: ", test.title(), line(&drive));
        if !matches!(self.ask(&prompt)?.as_deref(), Some("c" | "C")) {
            writeln!(self.out, "Đã huỷ.")?;
            return Ok(());
        }
        let (stamp, when) = timestamp();
        writeln!(self.out, "Đang mở thiết bị...")?;
        let outcome = match self.host.open(&drive, allow_system) {
            Ok(device) => checks::run(&plan, device.as_ref(), &drive, self.host, &mut self.out)?,
            Err(e) => Outcome::failed(e),
        };
        let verdict = if outcome.passed { "PASS" } else { "FAIL" };
        writeln!(self.out, "\nKết quả: {verdict}")?;
        for note in &outcome.notes {
            writeln!(self.out, "  {note}")?;
        }

        let speed = if outcome.seconds > 0.0 {
            outcome.bytes as f64 / outcome.seconds / 1e6
        } else {
            0.0
        };
        let memory = self.host.peak_memory().map_or("không rõ".into(), human);
        let mut report = format!(
            "FZ STORAGE TEST {}\nThời điểm (UTC): {when}\nBài kiểm tra: {}\n\n{}\n\n\
             Phương pháp đọc: PhysicalDriveReader (GENERIC_READ, căn chỉnh theo sector)\n\
             Tổng dữ liệu đã đọc: {} byte\nThời gian: {:.2} s\nTốc độ trung bình: {speed:.1} MB/s\n\
             Số lỗi đọc: {}\nByte không đọc được: {}\nĐỉnh bộ nhớ tiến trình: {memory}\n\
             Kết quả: {verdict}\n\nChi tiết:\n",
            env!("CARGO_PKG_VERSION"),
            test.title(),
            details(&drive),
            outcome.bytes,
            outcome.seconds,
            outcome.errors,
            outcome.lost,
        );
        for note in &outcome.notes {
            report.push_str(note);
            report.push('\n');
        }
        // Kiểm tra lại ngay trước khi ghi: thư mục hoặc ổ đĩa có thể đã đổi.
        if let Err(reason) = self.host.check_output(&folder, drive.number) {
            writeln!(self.out, "KHÔNG ghi báo cáo: {reason}")?;
            return Ok(());
        }
        let name = format!("{stamp}-disk{}-{test:?}", drive.number).to_lowercase();
        match save(&folder, &name, &report) {
            Ok(path) => writeln!(self.out, "Báo cáo: {}", path.display())?,
            Err(e) => writeln!(self.out, "Không ghi được báo cáo: {e}")?,
        }
        Ok(())
    }

    /// Hỏi tham số riêng của từng bài. `None`: người dùng bỏ.
    fn plan(&mut self, test: Test, drive: &DriveInfo) -> io::Result<Option<checks::Plan>> {
        use checks::Plan;
        Ok(match test {
            Test::Open => Some(Plan::Open),
            Test::Random => Some(Plan::Random),
            Test::Full => Some(Plan::Full { hash: false }),
            Test::Hash => Some(Plan::Full { hash: true }),
            Test::Sectors => {
                let count = drive
                    .size
                    .checked_div(u64::from(drive.logical_sector))
                    .unwrap_or(0);
                let text = self.ask(&format!(
                    "Số sector (LBA 0..{}), cách nhau bằng dấu phẩy, Enter = đầu, giữa, cuối: ",
                    count.saturating_sub(1)
                ))?;
                let Some(text) = text else { return Ok(None) };
                let parsed: Result<Vec<u64>, _> = text
                    .split(',')
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| s.trim().parse::<u64>())
                    .collect();
                match parsed {
                    Ok(list) if list.is_empty() => {
                        Some(Plan::Sectors(vec![0, count / 2, count.saturating_sub(1)]))
                    }
                    Ok(list) => Some(Plan::Sectors(list)),
                    Err(_) => {
                        writeln!(self.out, "Số sector không hợp lệ.")?;
                        None
                    }
                }
            }
            Test::Sequential => {
                let Some(text) = self.ask("Đọc bao nhiêu GB (Enter = 1): ")? else {
                    return Ok(None);
                };
                let text = if text.is_empty() { "1" } else { &text };
                match text.parse::<u64>() {
                    Ok(gb) if gb > 0 => Some(Plan::Sequential(gb.saturating_mul(1_000_000_000))),
                    _ => {
                        writeln!(self.out, "Số GB không hợp lệ.")?;
                        None
                    }
                }
            }
            Test::Compare => {
                let Some(path) = self.ask("Đường dẫn file image (.img hoặc .vhd cố định): ")?
                else {
                    return Ok(None);
                };
                let path = PathBuf::from(path.trim_matches('"'));
                if !path.is_file() {
                    writeln!(self.out, "Không tìm thấy file image.")?;
                    None
                } else {
                    Some(Plan::Compare(path))
                }
            }
        })
    }

    fn history(&mut self) -> io::Result<()> {
        let mut names: Vec<String> = fs::read_dir(&self.reports)
            .map(|dir| {
                dir.filter_map(|e| e.ok()?.file_name().into_string().ok())
                    .filter(|n| n.ends_with(".txt"))
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        if names.is_empty() {
            writeln!(
                self.out,
                "Chưa có báo cáo trong {}.",
                self.reports.display()
            )?;
            return Ok(());
        }
        for (i, name) in names.iter().enumerate() {
            let verdict = fs::read_to_string(self.reports.join(name))
                .ok()
                .and_then(|t| {
                    t.lines()
                        .find_map(|l| l.strip_prefix("Kết quả: ").map(String::from))
                })
                .unwrap_or_default();
            writeln!(self.out, "  {:>3}. {name}  {verdict}", i.saturating_add(1))?;
        }
        let Some(text) = self.ask("Xem báo cáo số (Enter để quay lại): ")? else {
            return Ok(());
        };
        if let Some(name) = text
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|i| names.get(i))
        {
            match fs::read_to_string(self.reports.join(name)) {
                Ok(body) => writeln!(self.out, "\n{body}")?,
                Err(e) => writeln!(self.out, "Không đọc được: {e}")?,
            }
        }
        Ok(())
    }
}

/// Không ghi đè báo cáo cũ.
fn save(folder: &std::path::Path, name: &str, body: &str) -> io::Result<PathBuf> {
    fs::create_dir_all(folder)?;
    let mut last = io::Error::from(io::ErrorKind::AlreadyExists);
    for n in 0..100 {
        let path = folder.join(match n {
            0 => format!("{name}.txt"),
            _ => format!("{name}-{n}.txt"),
        });
        match fs::File::options().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                file.write_all(body.as_bytes())?;
                return Ok(path);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => last = e,
            Err(e) => return Err(e),
        }
    }
    Err(last)
}
