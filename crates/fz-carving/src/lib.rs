//! Carving theo cấu trúc định dạng, dùng khi không còn metadata.
//!
//! Kết quả chỉ là nội dung: không có tên, đường dẫn, và không bao giờ được coi là `Complete`.

mod jpeg;
mod mp4;
mod pdf;
mod png;
mod window;
mod zip;

use std::io::Write;

use fz_core::{ContentCheck, Error, Result};
use fz_storage::{read_lossy, StorageReader};
pub use window::Window;

/// Mức bằng chứng về tính toàn vẹn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Validation {
    /// Mọi byte nội dung được checksum của chính định dạng xác nhận.
    Verified,
    /// Cấu trúc đọc được từ đầu đến cuối, không có checksum cho nội dung.
    Structured,
    /// Chỉ khớp đầu và cuối.
    Weak,
}

#[derive(Debug)]
pub struct Carved {
    pub offset: u64,
    pub extension: &'static str,
    pub validation: Validation,
    pub content: Content,
    pub note: &'static str,
}

/// Nội dung tìm được: đã ghép trong RAM, hoặc một đoạn liên tục trên nguồn (file lớn).
#[derive(Debug)]
pub enum Content {
    Bytes(Vec<u8>),
    Range { offset: u64, len: u64 },
}

impl Content {
    pub fn len(&self) -> u64 {
        match self {
            Content::Bytes(v) => v.len() as u64,
            Content::Range { len, .. } => *len,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn write_to(&self, source: &dyn StorageReader, out: &mut dyn Write) -> Result<()> {
        match self {
            Content::Bytes(v) => out.write_all(v)?,
            Content::Range { offset, len } => {
                let mut buf = vec![0u8; CHUNK];
                let mut done = 0u64;
                while done < *len {
                    let n = usize::try_from(len.saturating_sub(done))
                        .unwrap_or(CHUNK)
                        .min(CHUNK);
                    let part = buf.get_mut(..n).ok_or(Error::Invalid("vị trí buffer"))?;
                    source.read_exact_at(offset.saturating_add(done), part)?;
                    out.write_all(part)?;
                    done = done.saturating_add(n as u64);
                }
            }
        }
        Ok(())
    }
}

/// Một định dạng nhận ra được tại vị trí đang xét.
pub(crate) struct Found {
    pub extension: &'static str,
    pub validation: Validation,
    pub content: Content,
    pub note: &'static str,
    /// Số byte liên tục đã dùng tính từ đầu; 0 nếu file ghép từ nhiều mảnh.
    pub consumed: u64,
}

pub struct Options {
    /// Kích thước cluster, dùng khi thử ghép mảnh.
    pub cluster: u64,
    /// Vị trí đầu volume, để biên cluster được tính đúng.
    pub origin: u64,
    /// Các khoảng [đầu, cuối) không quét (ví dụ cluster đang cấp phát), đã sắp xếp.
    pub skip: Vec<(u64, u64)>,
}

const CHUNK: usize = 1 << 20;
const STEP: usize = 512;

fn identify(window: &mut Window, options: &Options, head: &[u8]) -> Option<Found> {
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        png::carve(window, options)
    } else if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        jpeg::carve(window)
    } else if head.starts_with(b"PK\x03\x04") {
        zip::carve(window)
    } else if head.get(4..8) == Some(b"ftyp".as_slice()) {
        mp4::carve(window.source(), window.start())
    } else if head.starts_with(b"%PDF-") {
        pdf::carve(window)
    } else {
        None
    }
}

/// Kiểm nội dung một file đã ghi ra, theo đuôi tên của nó. Đuôi không nhận ra, hoặc
/// nội dung không đủ để kết luận, là `NotChecked`.
pub fn check(source: &dyn StorageReader, extension: &str) -> ContentCheck {
    let Ok(len) = usize::try_from(source.len()) else {
        return ContentCheck::NotChecked;
    };
    if len == 0 || len > window::LIMIT {
        return ContentCheck::NotChecked;
    }
    let mut window = Window::new(source, 0);
    let structured = |found: Option<Found>| match found {
        Some(f) if f.consumed == len as u64 && f.validation != Validation::Weak => {
            ContentCheck::Structure
        }
        _ => ContentCheck::NotChecked,
    };
    match extension.to_ascii_lowercase().as_str() {
        "png" => png::check(&mut window, len),
        "zip" | "docx" | "xlsx" | "pptx" => zip::check(&mut window, len),
        "jpg" | "jpeg" => structured(jpeg::carve(&mut window)),
        "pdf" => structured(pdf::carve(&mut window)),
        "mp4" | "mov" => structured(mp4::carve(source, 0)),
        _ => ContentCheck::NotChecked,
    }
}

/// Quét các biên 512 byte; gọi `found` cho mỗi ứng viên.
/// Trả về số byte không đọc được.
pub fn carve(source: &dyn StorageReader, options: &Options, found: &mut dyn FnMut(Carved)) -> u64 {
    let mut unreadable = 0u64;
    let total = source.len();
    let mut chunk = vec![0u8; CHUNK];
    let mut offset = 0u64;
    // Bỏ qua phần nằm trong file liên tục đã lấy ra.
    let mut covered = 0u64;
    while offset < total {
        let len = usize::try_from(total.saturating_sub(offset))
            .unwrap_or(CHUNK)
            .min(CHUNK);
        let Some(part) = chunk.get_mut(..len) else {
            break;
        };
        unreadable = unreadable.saturating_add(read_lossy(source, offset, part));
        {
            for (i, head) in part.chunks(STEP).enumerate() {
                let at = offset.saturating_add(i.saturating_mul(STEP) as u64);
                let next = options.skip.partition_point(|&(_, end)| end <= at);
                let skipped = options.skip.get(next).is_some_and(|&(from, _)| from <= at);
                if skipped || at < covered {
                    continue;
                }
                let mut window = Window::new(source, at);
                let Some(f) = identify(&mut window, options, head) else {
                    continue;
                };
                covered = at.saturating_add(f.consumed);
                found(Carved {
                    offset: at,
                    extension: f.extension,
                    validation: f.validation,
                    content: f.content,
                    note: f.note,
                });
            }
        }
        offset = offset.saturating_add(len as u64);
    }
    unreadable
}
