//! Mục [12]: tạo ảnh một đĩa đang mở chỉ đọc, ghi sang đĩa khác.

use std::io::{self, BufRead, Write};
use std::path::PathBuf;

use fz_imaging::{Identity, Options};

use crate::recover::Borrowed;
use crate::{details, human, line, save, timestamp, App};

impl<R: BufRead, W: Write> App<'_, R, W> {
    pub(crate) fn image(&mut self) -> io::Result<()> {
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
                "Lưu ý: đĩa đang Online. Windows có thể ghi trong lúc tạo ảnh, nên ảnh có thể \
                 không phải một thời điểm duy nhất."
            )?;
        }
        writeln!(
            self.out,
            "File ảnh to bằng cả đĩa: {} ({} byte). Ổ đích phải đủ chỗ; FAT32 chỉ chứa được file dưới 4 GB.",
            human(drive.size),
            drive.size
        )?;
        let Some(path) = self.image_path(drive.number)? else {
            return Ok(());
        };
        let Some(reports) = self.report_folder(&[drive.number])? else {
            return Ok(());
        };
        let prompt = format!(
            "Tạo ảnh {} vào {}. Gõ c để bắt đầu: ",
            line(&drive),
            path.display()
        );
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
        if let Some(parent) = path.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                writeln!(self.out, "Không tạo được thư mục: {e}")?;
                return Ok(());
            }
            // Kiểm lại sau khi thư mục đã tồn tại thật.
            if let Err(reason) = self.host.check_output(parent, drive.number) {
                writeln!(self.out, "Từ chối: {reason}")?;
                return Ok(());
            }
        }
        let id = Identity {
            length: device.len(),
            sector: drive.logical_sector,
            physical_sector: drive.physical_sector,
            model: drive.model.clone(),
            serial: drive.identity.clone(),
        };
        writeln!(
            self.out,
            "Ctrl+C để dừng; chạy lại cùng đường dẫn để làm tiếp."
        )?;
        let host = self.host;
        let out = &mut self.out;
        let mut shown = u64::MAX;
        let mut console = Ok(());
        let result = fz_imaging::create(
            &Borrowed(device.as_ref()),
            &id,
            &path,
            &Options::default(),
            &mut |done, total| {
                let permille = done.saturating_mul(1000).checked_div(total).unwrap_or(0);
                if permille != shown {
                    shown = permille;
                    console = write!(
                        out,
                        "\r  {}.{}%  {} / {}",
                        permille / 10,
                        permille % 10,
                        human(done),
                        human(total)
                    )
                    .and_then(|()| out.flush());
                }
                !host.cancelled()
            },
        );
        console?;
        writeln!(self.out)?;
        let (verdict, text) = match result {
            Ok(s) => {
                let bad = s.failed;
                let verdict = if s.cancelled {
                    "ĐÃ DỪNG (chạy lại để làm tiếp)"
                } else if bad > 0 {
                    "XONG, CÓ VÙNG KHÔNG ĐỌC ĐƯỢC"
                } else {
                    "XONG"
                };
                (
                    verdict,
                    format!(
                        "Tiếp tục từ lần trước: {}\nĐọc tốt: {} byte\nĐọc được nhưng chậm: {} byte\n\
                         Không đọc được: {bad} byte\nChưa đọc: {} byte",
                        if s.resumed { "có" } else { "không" },
                        s.good,
                        s.slow,
                        s.not_read.saturating_add(s.skipped),
                    ),
                )
            }
            Err(e) => ("LỖI", e.to_string()),
        };
        writeln!(self.out, "Kết quả: {verdict}\n{text}")?;
        let (stamp, when) = timestamp();
        let report = format!(
            "FZ STORAGE TEST {}\nThời điểm (UTC): {when}\nBài kiểm tra: Tạo ảnh đĩa\n\n{}\n\n\
             File ảnh: {}\nBản đồ sector: {}\nKết quả: {verdict}\n{text}\n",
            env!("CARGO_PKG_VERSION"),
            details(&drive),
            path.display(),
            fz_imaging::map_path(&path).display(),
        );
        if let Err(reason) = self.host.check_output(&reports, drive.number) {
            writeln!(self.out, "KHÔNG ghi báo cáo: {reason}")?;
            return Ok(());
        }
        match save(
            &reports,
            &format!("{stamp}-disk{}-image", drive.number),
            &report,
        ) {
            Ok(saved) => writeln!(self.out, "Báo cáo: {}", saved.display())?,
            Err(e) => writeln!(self.out, "Không ghi được báo cáo: {e}")?,
        }
        Ok(())
    }

    /// File ảnh phải nằm trên đĩa khác nguồn.
    fn image_path(&mut self, source: u32) -> io::Result<Option<PathBuf>> {
        loop {
            let Some(text) = self.ask(
                "\nĐường dẫn file ảnh trên đĩa KHÁC, ví dụ E:\\anh\\usb.img (Enter để huỷ): ",
            )?
            else {
                return Ok(None);
            };
            if text.is_empty() {
                return Ok(None);
            }
            let path = PathBuf::from(text.trim_matches('"'));
            match path.parent() {
                Some(parent) if path.is_absolute() && path.file_name().is_some() => {
                    match self.host.check_output(parent, source) {
                        Ok(()) => return Ok(Some(path)),
                        Err(reason) => writeln!(self.out, "Từ chối: {reason}")?,
                    }
                }
                _ => writeln!(self.out, "Hãy nhập đường dẫn đầy đủ tới một file.")?,
            }
        }
    }
}
