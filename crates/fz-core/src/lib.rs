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

/// Mức độ tin cậy của một kết quả khôi phục.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Mapping đầy đủ, record còn nguyên. Chưa phải xác minh nội dung bằng hash.
    Complete,
    /// Mất một phần dữ liệu.
    Partial,
    /// Đọc được nhưng không có gì bảo đảm nội dung còn đúng.
    Unverified,
    /// Chỉ còn metadata.
    MetadataOnly,
    /// Chỉ còn nội dung, tên và đường dẫn gốc không xác minh được.
    ContentOnly,
    /// Vùng dữ liệu đã bị cấp phát lại.
    Corrupted,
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
    fn rejects_out_of_bounds_and_overflow() {
        assert!(u32_at(&[0; 4], 1).is_err());
        assert!(u64_at(&[0; 4], usize::MAX).is_err());
    }
}
