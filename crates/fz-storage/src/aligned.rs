//! Đọc theo sector từ một thiết bị khối, phục vụ yêu cầu ở offset và độ dài bất kỳ.

use std::sync::{Mutex, PoisonError};

use fz_core::{Error, Result};

use crate::StorageReader;

/// Thiết bị chỉ nhận yêu cầu đọc đã căn chỉnh theo sector. Cố ý không có hàm ghi.
pub trait SectorDevice {
    /// Dung lượng tính bằng byte, là bội của `sector_size`.
    fn len(&self) -> u64;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn sector_size(&self) -> u32;

    /// `offset` và `buf.len()` là bội của sector, nằm trong thiết bị; địa chỉ của
    /// `buf` chia hết cho 4096. Trả về số byte đọc được.
    fn read_sectors(&self, offset: u64, buf: &mut [u8]) -> Result<usize>;
}

/// Lượng dữ liệu tối đa cho một lệnh đọc xuống thiết bị.
const TRANSFER: usize = 1 << 20;
const MEMORY_ALIGN: usize = 4096;

pub struct AlignedReader<D> {
    device: D,
    sector: u64,
    bounce: Mutex<Vec<u8>>,
}

impl<D: SectorDevice> AlignedReader<D> {
    pub fn new(device: D) -> Result<Self> {
        let sector = u64::from(device.sector_size());
        if !(512..=65536).contains(&sector) || !sector.is_power_of_two() {
            return Err(Error::Invalid("kích thước sector không hỗ trợ"));
        }
        if device.len() == 0 || !device.len().is_multiple_of(sector) {
            return Err(Error::Invalid("dung lượng không phải bội của sector"));
        }
        Ok(Self {
            device,
            sector,
            bounce: Mutex::new(vec![0; TRANSFER.saturating_add(MEMORY_ALIGN)]),
        })
    }

    pub fn device(&self) -> &D {
        &self.device
    }
}

impl<D: SectorDevice> StorageReader for AlignedReader<D> {
    fn len(&self) -> u64 {
        self.device.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        const RANGE: Error = Error::Invalid("phạm vi đọc");
        let left = self.device.len().saturating_sub(offset);
        if left == 0 || buf.is_empty() {
            return Ok(0);
        }
        let within = offset.checked_rem(self.sector).ok_or(RANGE)?;
        let start = offset.checked_sub(within).ok_or(RANGE)?;
        let within = usize::try_from(within).map_err(|_| RANGE)?;
        let want = buf
            .len()
            .min(usize::try_from(left).unwrap_or(usize::MAX))
            .min(TRANSFER.saturating_sub(within));
        let span = within
            .checked_add(want)
            .and_then(|n| n.checked_next_multiple_of(usize::try_from(self.sector).ok()?))
            .filter(|n| *n <= TRANSFER)
            .ok_or(RANGE)?;

        let mut bounce = self.bounce.lock().unwrap_or_else(PoisonError::into_inner);
        let skip = bounce.as_ptr().align_offset(MEMORY_ALIGN);
        let aligned = bounce
            .get_mut(skip..)
            .and_then(|b| b.get_mut(..span))
            .ok_or(RANGE)?;
        let got = self.device.read_sectors(start, aligned)?.min(span);
        let n = got.saturating_sub(within).min(want);
        if n == 0 {
            return Err(Error::Io(std::io::ErrorKind::UnexpectedEof.into()));
        }
        let from = aligned
            .get(within..)
            .and_then(|b| b.get(..n))
            .ok_or(RANGE)?;
        buf.get_mut(..n).ok_or(RANGE)?.copy_from_slice(from);
        Ok(n)
    }
}

#[cfg(test)]
#[allow(
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::panic
)]
mod tests {
    use super::*;

    /// Thiết bị giả: từ chối mọi yêu cầu lệch sector, như Windows với ổ thật.
    struct Strict {
        data: Vec<u8>,
        sector: u32,
    }

    impl SectorDevice for Strict {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }
        fn sector_size(&self) -> u32 {
            self.sector
        }
        fn read_sectors(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
            let s = self.sector as usize;
            let at = offset as usize;
            assert!(
                at.is_multiple_of(s) && buf.len().is_multiple_of(s),
                "lệch sector"
            );
            assert!(at + buf.len() <= self.data.len(), "vượt cuối");
            assert_eq!(buf.as_ptr() as usize % MEMORY_ALIGN, 0, "lệch bộ nhớ");
            buf.copy_from_slice(&self.data[at..at + buf.len()]);
            Ok(buf.len())
        }
    }

    fn check(sector: u32) {
        let data: Vec<u8> = (0..3 * TRANSFER).map(|i| (i % 253) as u8).collect();
        let size = data.len();
        let reader = AlignedReader::new(Strict {
            data: data.clone(),
            sector,
        })
        .unwrap();
        for (at, len) in [
            (0, 1),
            (1, 511),
            (511, 2),
            (4095, 4098),
            (TRANSFER - 3, 9),
            (7, 2 * TRANSFER),
            (size - 1, 1),
            (size - 5000, 5000),
        ] {
            let mut buf = vec![0; len];
            reader.read_exact_at(at as u64, &mut buf).unwrap();
            assert_eq!(buf, data[at..at + len], "offset {at} dài {len}");
        }
        assert!(reader.read_exact_at(size as u64 - 1, &mut [0; 2]).is_err());
        assert!(reader.read_exact_at(u64::MAX, &mut [0; 2]).is_err());
        assert_eq!(reader.read_at(size as u64, &mut [0; 2]).unwrap(), 0);
    }

    #[test]
    fn sector_512() {
        check(512);
    }

    #[test]
    fn sector_4096() {
        check(4096);
    }

    #[test]
    fn rejects_bad_geometry() {
        for (len, sector) in [(1000, 512), (4096, 0), (4096, 3000), (0, 512)] {
            let device = Strict {
                data: vec![0; len],
                sector,
            };
            assert!(AlignedReader::new(device).is_err(), "{len}/{sector}");
        }
    }
}
