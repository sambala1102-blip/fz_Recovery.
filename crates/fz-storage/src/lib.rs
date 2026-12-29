//! Truy cập nguồn dữ liệu CHỈ ĐỌC. Crate này cố ý không có API ghi.

mod aligned;
pub use aligned::{AlignedReader, SectorDevice};

use std::collections::BTreeSet;
use std::fs::File;
use std::path::Path;
use std::sync::Mutex;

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

/// File image raw (.img, .dd). Thiết bị vật lý dùng `AlignedReader`.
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

/// Kích thước một khối đệm và số khối giữ lại.
const BLOCK: usize = 256 * 1024;
const SLOTS: usize = 8;

/// Đệm đọc cho các lần đọc nhỏ, rải rác (MFT record, INDX). Chỉ đổi số lần đọc
/// nguồn, không đổi dữ liệu: khối nào đọc lỗi thì đọc thẳng đúng phần được yêu cầu.
pub struct CachedReader<R> {
    inner: R,
    cache: Mutex<Cache>,
}

#[derive(Default)]
struct Cache {
    /// Khối dùng gần nhất đứng cuối.
    blocks: Vec<(u64, Vec<u8>)>,
    failed: BTreeSet<u64>,
}

impl<R: StorageReader> CachedReader<R> {
    pub fn new(inner: R) -> Self {
        Self {
            inner,
            cache: Mutex::default(),
        }
    }

    /// Chép phần nằm trong một khối đệm. `None`: để nguồn tự đọc.
    fn cached(&self, offset: u64, buf: &mut [u8]) -> Option<usize> {
        let block = BLOCK as u64;
        let number = offset.checked_div(block)?;
        let start = number.checked_mul(block)?;
        let within = usize::try_from(offset.checked_sub(start)?).ok()?;
        let mut cache = self.cache.lock().ok()?;
        if let Some(i) = cache.blocks.iter().position(|(n, _)| *n == number) {
            let hit = cache.blocks.remove(i);
            cache.blocks.push(hit);
        } else {
            if cache.failed.contains(&number) {
                return None;
            }
            let len = usize::try_from(self.inner.len().checked_sub(start)?)
                .unwrap_or(BLOCK)
                .min(BLOCK);
            let mut data = if cache.blocks.len() >= SLOTS {
                cache.blocks.remove(0).1
            } else {
                Vec::new()
            };
            data.resize(len, 0);
            if self.inner.read_exact_at(start, &mut data).is_err() {
                cache.failed.insert(number);
                return None;
            }
            cache.blocks.push((number, data));
        }
        let data = cache.blocks.last()?.1.get(within..)?;
        let n = data.len().min(buf.len());
        buf.get_mut(..n)?.copy_from_slice(data.get(..n)?);
        (n > 0).then_some(n)
    }
}

impl<R: StorageReader> StorageReader for CachedReader<R> {
    fn len(&self) -> u64 {
        self.inner.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        if buf.len() < BLOCK {
            if let Some(n) = self.cached(offset, buf) {
                return Ok(n);
            }
        }
        self.inner.read_at(offset, buf)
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
    fn cache_returns_same_bytes_across_blocks() {
        struct Pattern;
        impl StorageReader for Pattern {
            fn len(&self) -> u64 {
                3_000_000
            }
            fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
                let left = usize::try_from(self.len().saturating_sub(offset)).unwrap();
                let n = buf.len().min(left);
                for (i, b) in buf.iter_mut().take(n).enumerate() {
                    *b = ((offset as usize + i) % 251) as u8;
                }
                Ok(n)
            }
        }
        let cached = CachedReader::new(Pattern);
        for (at, len) in [
            (0usize, 1024usize),
            (BLOCK - 100, 4096),
            (BLOCK * 9, 512),
            (0, 1024),
            (2_999_000, 1000),
            (100, BLOCK * 2),
        ] {
            let (mut a, mut b) = (vec![0u8; len], vec![0u8; len]);
            Pattern.read_exact_at(at as u64, &mut a).unwrap();
            cached.read_exact_at(at as u64, &mut b).unwrap();
            assert_eq!(a, b, "offset {at}");
        }
        assert!(cached.read_exact_at(2_999_900, &mut [0u8; 512]).is_err());
    }

    #[test]
    fn cache_keeps_bad_sector_behaviour() {
        let cached = CachedReader::new(OneBadSector);
        let mut buf = vec![0u8; 65536];
        assert_eq!(read_lossy(&cached, 0, &mut buf), 512);
        assert!(cached.read_exact_at(0, &mut [0u8; 1024]).is_ok());
        assert!(cached.read_exact_at(8192, &mut [0u8; 512]).is_err());
    }

    #[test]
    fn rejects_directory() {
        assert!(ImageReader::open(std::env::temp_dir()).is_err());
    }
}
