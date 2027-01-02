//! Kiểu lỗi chung và các hàm đọc số little-endian có kiểm tra biên.

use std::fmt;

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    /// Yêu cầu đọc vượt ra ngoài nguồn dữ liệu hoặc ngoài buffer.
    OutOfBounds {
        offset: u64,
        len: u64,
        limit: u64,
    },
    /// Dữ liệu trên đĩa không hợp lệ.
    Invalid(&'static str),
}

/// Mức độ tin cậy của một kết quả khôi phục. Thứ tự ưu tiên xem `final_status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Đủ byte, không lỗi đọc, và nội dung được checksum xác nhận (hoặc nằm ngay
    /// trong MFT record đã qua kiểm fixup).
    Complete,
    /// Biết rõ có khoảng không lấy được: thiếu data run hoặc lỗi đọc.
    Partial,
    /// Đủ byte theo metadata nhưng không có gì xác nhận nội dung còn đúng.
    Unverified,
    /// Không lấy được byte nào.
    MetadataOnly,
    /// Chỉ còn nội dung, tên và đường dẫn gốc không xác minh được.
    ContentOnly,
    /// Có bằng chứng byte đọc ra là sai (checksum không khớp).
    Corrupted,
}

/// Trục 1: metadata của file còn ở dạng nào.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Metadata {
    /// Còn MFT record.
    Record,
    /// Chỉ còn tên trong index hoặc nhật ký.
    NameOnly,
    #[default]
    None,
}

/// Trục 2: tên và đường dẫn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PathState {
    Full,
    /// Chuỗi thư mục cha bị đứt.
    Broken,
    #[default]
    None,
}

/// Trục 3: vị trí dữ liệu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mapping {
    Resident,
    Full,
    Missing,
    #[default]
    None,
}

/// Cluster theo $Bitmap hiện tại. Cấp phát lại KHÔNG chứng minh đã bị ghi đè.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Allocation {
    Free,
    Allocated,
    Partly,
    #[default]
    Unknown,
}

/// Trục 4: kết quả kiểm nội dung sau khi đọc.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ContentCheck {
    /// Checksum của chính định dạng file khớp toàn bộ.
    Checksum,
    /// Chỉ cấu trúc đọc được, không có checksum.
    Structure,
    #[default]
    NotChecked,
    /// Checksum không khớp.
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Evidence {
    pub metadata: Metadata,
    pub path: PathState,
    pub mapping: Mapping,
    pub allocation: Allocation,
    /// `false` khi có mâu thuẫn hoặc ghép theo phỏng đoán: checksum đúng cũng
    /// không được nâng lên `Complete`.
    pub may_complete: bool,
}

/// Trạng thái sau khi đã đọc nội dung. `preliminary` là đánh giá từ metadata.
pub fn final_status(
    preliminary: Status,
    evidence: Evidence,
    read_errors: bool,
    check: ContentCheck,
) -> Status {
    match preliminary {
        Status::ContentOnly | Status::MetadataOnly => preliminary,
        _ if read_errors => Status::Partial,
        _ if check == ContentCheck::Failed => Status::Corrupted,
        _ if evidence.mapping == Mapping::Missing => Status::Partial,
        _ if check == ContentCheck::Checksum && evidence.may_complete => Status::Complete,
        _ => preliminary,
    }
}

/// Thời gian NTFS (FILETIME: 100 ns từ 1601-01-01 UTC).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Times {
    pub created: u64,
    pub modified: u64,
}

/// Số FILETIME của 1970-01-01.
pub const UNIX_EPOCH_FILETIME: u64 = 116_444_736_000_000_000;

/// "YYYY-MM-DDTHH:MM:SSZ"; chuỗi rỗng nếu giá trị vô lý.
pub fn filetime_utc(value: u64) -> String {
    let Some(secs) = value
        .checked_sub(UNIX_EPOCH_FILETIME)
        .map(|v| v / 10_000_000)
        .filter(|s| *s < 253_402_300_800)
    else {
        return String::new();
    };
    let (days, rest) = (secs / 86_400, secs % 86_400);
    // Thuật toán ngày dân dụng (Howard Hinnant), mốc 0000-03-01.
    #[allow(clippy::arithmetic_side_effects)]
    let (year, month, day) = {
        let z = days + 719_468;
        let era = z / 146_097;
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        (yoe + era * 400 + u64::from(month <= 2), month, day)
    };
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest / 60 % 60,
        rest % 60
    )
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "lỗi I/O: {e}"),
            Error::OutOfBounds { offset, len, limit } => write!(
                f,
                "đọc ngoài giới hạn: offset {offset}, dài {len}, giới hạn {limit}"
            ),
            Error::Invalid(what) => write!(f, "dữ liệu không hợp lệ: {what}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

/// Lấy đúng N byte tại `offset`, trả lỗi thay vì panic.
pub fn bytes<const N: usize>(buf: &[u8], offset: usize) -> Result<[u8; N]> {
    offset
        .checked_add(N)
        .and_then(|end| buf.get(offset..end))
        .and_then(|s| <[u8; N]>::try_from(s).ok())
        .ok_or(Error::OutOfBounds {
            offset: offset as u64,
            len: N as u64,
            limit: buf.len() as u64,
        })
}

pub fn u8_at(buf: &[u8], offset: usize) -> Result<u8> {
    Ok(u8::from_le_bytes(bytes(buf, offset)?))
}

pub fn u16_at(buf: &[u8], offset: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(bytes(buf, offset)?))
}

pub fn u32_at(buf: &[u8], offset: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(bytes(buf, offset)?))
}

pub fn u64_at(buf: &[u8], offset: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(bytes(buf, offset)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_little_endian() {
        assert_eq!(u32_at(&[1, 0, 0, 0], 0).unwrap(), 1);
    }

    #[test]
    fn formats_filetime() {
        assert_eq!(filetime_utc(UNIX_EPOCH_FILETIME), "1970-01-01T00:00:00Z");
        // 2024-02-29 12:34:56 UTC.
        let t = UNIX_EPOCH_FILETIME + 1_709_210_096 * 10_000_000;
        assert_eq!(filetime_utc(t), "2024-02-29T12:34:56Z");
        assert_eq!(filetime_utc(0), "");
        assert_eq!(filetime_utc(u64::MAX), "");
    }

    #[test]
    fn rejects_out_of_bounds_and_overflow() {
        assert!(u32_at(&[0; 4], 1).is_err());
        assert!(u64_at(&[0; 4], usize::MAX).is_err());
    }
}
