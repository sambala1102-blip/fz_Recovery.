//! Truy cập nguồn dữ liệu CHỈ ĐỌC. Crate này cố ý không có API ghi.

use std::fs::File;
use std::path::Path;

use fz_core::{Error, Result};

pub trait StorageReader {
    /// Tổng kích thước nguồn, tính bằng byte.
    fn len(&self) -> u64;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Đọc tại `offset`. Có thể trả về ít hơn `buf.len()` (cuối nguồn).
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize>;

    /// Đọc đủ `buf.len()` byte, hoặc trả lỗi.
    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        let out_of_bounds = Error::OutOfBounds {
            offset,
            len: buf.len() as u64,
            limit: self.len(),
        };
        match offset.checked_add(buf.len() as u64) {
            Some(end) if end <= self.len() => {}
            _ => return Err(out_of_bounds),
        }
        let mut done = 0usize;
        while done < buf.len() {
            let at = offset.saturating_add(done as u64);
            let rest = buf.get_mut(done..).ok_or(Error::Invalid("vị trí buffer"))?;
            match self.read_at(at, rest) {
                Ok(0) => return Err(Error::Io(std::io::ErrorKind::UnexpectedEof.into())),
                Ok(n) => done = done.saturating_add(n),
                Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

/// File image raw (.img, .dd). Thiết bị vật lý chưa được hỗ trợ.
pub struct ImageReader {
    file: File,
    len: u64,
}

impl ImageReader {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let file = File::options().read(true).open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(Error::Invalid("nguồn phải là file image thông thường"));
        }
        Ok(Self {
            len: meta.len(),
            file,
        })
    }
}

impl StorageReader for ImageReader {
    fn len(&self) -> u64 {
        self.len
    }

    #[cfg(unix)]
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        Ok(std::os::unix::fs::FileExt::read_at(
            &self.file, buf, offset,
        )?)
    }

    #[cfg(windows)]
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        Ok(std::os::windows::fs::FileExt::seek_read(
            &self.file, buf, offset,
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_enforces_bounds() {
        let path = std::env::temp_dir().join(format!("fz-storage-{}.img", std::process::id()));
        std::fs::write(&path, [1u8, 2, 3, 4]).unwrap();
        let r = ImageReader::open(&path).unwrap();
        let mut buf = [0u8; 2];
        r.read_exact_at(2, &mut buf).unwrap();
        assert_eq!(buf, [3, 4]);
        assert!(r.read_exact_at(3, &mut buf).is_err());
        assert!(r.read_exact_at(u64::MAX, &mut buf).is_err());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_directory() {
        assert!(ImageReader::open(std::env::temp_dir()).is_err());
    }
}
