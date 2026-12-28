//! Carving theo cấu trúc định dạng, dùng khi không còn metadata.
//!
//! Kết quả chỉ là nội dung: không có tên, đường dẫn, và không bao giờ được coi là `Complete`.

mod jpeg;
mod pdf;
mod png;
mod window;
mod zip;

use fz_storage::StorageReader;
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
    pub data: Vec<u8>,
    pub note: &'static str,
}

/// Một định dạng nhận ra được tại vị trí đang xét.
pub(crate) struct Found {
    pub extension: &'static str,
    pub validation: Validation,
    pub data: Vec<u8>,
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
    } else if head.starts_with(b"%PDF-") {
        pdf::carve(window)
    } else {
        None
    }
}

/// Quét các biên 512 byte; gọi `found` cho mỗi ứng viên.
pub fn carve(source: &dyn StorageReader, options: &Options, found: &mut dyn FnMut(Carved)) {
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
        if source.read_exact_at(offset, part).is_ok() {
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
                    data: f.data,
                    note: f.note,
                });
            }
        }
        offset = offset.saturating_add(len as u64);
    }
}
