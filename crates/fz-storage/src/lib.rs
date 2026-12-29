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

/// Đọc càng nhiều càng tốt: vùng lỗi được thu nhỏ dần (4096 rồi 512 byte) và điền 0.
/// Trả về số byte không đọc được, để nơi gọi báo cho người dùng thay vì bỏ qua im lặng.
pub fn read_lossy(source: &dyn StorageReader, offset: u64, buf: &mut [u8]) -> u64 {
    if source.read_exact_at(offset, buf).is_ok() {
        return 0;
    }
    let mut lost = 0u64;
    let mut at = offset;
    for block in buf.chunks_mut(4096) {
        let size = block.len() as u64;
        if source.read_exact_at(at, block).is_err() {
            let mut sector_at = at;
            for sector in block.chunks_mut(512) {
                if source.read_exact_at(sector_at, sector).is_err() {
                    sector.fill(0);
                    lost = lost.saturating_add(sector.len() as u64);
                }
                sector_at = sector_at.saturating_add(sector.len() as u64);
            }
        }
        at = at.saturating_add(size);
    }
    lost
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

    /// Nguồn 64 KiB có một sector hỏng.
    struct OneBadSector;

    impl StorageReader for OneBadSector {
        fn len(&self) -> u64 {
            65536
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
            if offset < 8704 && offset.saturating_add(buf.len() as u64) > 8192 {
                return Err(Error::Invalid("sector hỏng"));
            }
            buf.fill(7);
            Ok(buf.len())
        }
    }

    #[test]
    fn bad_sector_loses_only_itself() {
        let mut buf = vec![0u8; 65536];
        assert_eq!(read_lossy(&OneBadSector, 0, &mut buf), 512);
        assert_eq!(buf.iter().filter(|&&b| b == 0).count(), 512);
        assert_eq!((buf[8191], buf[8192], buf[8704]), (7, 0, 7));
    }

    #[test]
    fn rejects_directory() {
        assert!(ImageReader::open(std::env::temp_dir()).is_err());
    }
}
