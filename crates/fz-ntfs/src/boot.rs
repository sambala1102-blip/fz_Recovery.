//! NTFS boot sector.

use fz_core::{bytes, u16_at, u64_at, u8_at, Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootSector {
    pub bytes_per_sector: u32,
    pub cluster_size: u32,
    /// Số sector của volume, KHÔNG tính backup boot sector nằm ngay sau đó.
    pub total_sectors: u64,
    pub mft_lcn: u64,
    pub mft_mirror_lcn: u64,
    pub record_size: u32,
    pub index_record_size: u32,
    pub serial: u64,
}

const MAX_CLUSTER: u64 = 2 * 1024 * 1024;

impl BootSector {
    pub fn parse(s: &[u8]) -> Result<Self> {
        if &bytes::<8>(s, 3)? != b"NTFS    " {
            return Err(Error::Invalid("không có OEM ID NTFS"));
        }
        if bytes::<2>(s, 510)? != [0x55, 0xAA] {
            return Err(Error::Invalid("thiếu chữ ký 55AA"));
        }
        let bps = u32::from(u16_at(s, 0x0B)?);
        if !(256..=4096).contains(&bps) || !bps.is_power_of_two() {
            return Err(Error::Invalid("bytes per sector"));
        }
        // Giá trị > 0x80 mã hoá 2^(256 - v), dùng cho cluster lớn.
        let raw = u8_at(s, 0x0D)?;
        let spc: u32 = if raw <= 0x80 {
            u32::from(raw)
        } else {
            1u32.checked_shl(256u32.saturating_sub(u32::from(raw)))
                .ok_or(Error::Invalid("sectors per cluster"))?
        };
        if !spc.is_power_of_two() {
            return Err(Error::Invalid("sectors per cluster"));
        }
        let cluster = u64::from(bps)
            .checked_mul(u64::from(spc))
            .filter(|c| *c <= MAX_CLUSTER)
            .ok_or(Error::Invalid("cluster quá lớn"))?;
        let cluster_size = u32::try_from(cluster).map_err(|_| Error::Invalid("cluster"))?;

        let total_sectors = u64_at(s, 0x28)?;
        // Đảm bảo mọi offset byte trong volume (kể cả backup) không tràn u64.
        if total_sectors == 0
            || total_sectors
                .checked_add(1)
                .and_then(|n| n.checked_mul(u64::from(bps)))
                .is_none()
        {
            return Err(Error::Invalid("total sectors"));
        }
        let total_clusters = total_sectors
            .checked_div(u64::from(spc))
            .ok_or(Error::Invalid("sectors per cluster"))?;
        let mft_lcn = u64_at(s, 0x30)?;
        let mft_mirror_lcn = u64_at(s, 0x38)?;
        if mft_lcn >= total_clusters || mft_mirror_lcn >= total_clusters {
            return Err(Error::Invalid("MFT LCN nằm ngoài volume"));
        }

        Ok(Self {
            bytes_per_sector: bps,
            cluster_size,
            total_sectors,
            mft_lcn,
            mft_mirror_lcn,
            record_size: unit_size(u8_at(s, 0x40)?, cluster_size)?,
            index_record_size: unit_size(u8_at(s, 0x44)?, cluster_size)?,
            serial: u64_at(s, 0x48)?,
        })
    }

    pub fn total_clusters(&self) -> u64 {
        self.total_sectors
            .checked_div(u64::from(
                self.cluster_size
                    .checked_div(self.bytes_per_sector)
                    .unwrap_or(0),
            ))
            .unwrap_or(0)
    }

    /// Offset (byte, tính từ đầu volume) của backup boot sector.
    pub fn backup_offset(&self) -> u64 {
        self.total_sectors
            .saturating_mul(u64::from(self.bytes_per_sector))
    }
}

/// Byte dương: số cluster. Byte âm (-v): 2^v byte.
fn unit_size(raw: u8, cluster_size: u32) -> Result<u32> {
    let v = i8::from_le_bytes([raw]);
    let size = if v > 0 {
        cluster_size.checked_mul(u32::from(raw))
    } else {
        1u32.checked_shl(u32::from(v.unsigned_abs()))
    };
    size.filter(|s| (512..=65536).contains(s) && s.is_power_of_two())
        .ok_or(Error::Invalid("kích thước record"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> [u8; 512] {
        let mut s = [0u8; 512];
        s[3..11].copy_from_slice(b"NTFS    ");
        s[0x0B..0x0D].copy_from_slice(&512u16.to_le_bytes());
        s[0x0D] = 8;
        s[0x28..0x30].copy_from_slice(&8000u64.to_le_bytes());
        s[0x30..0x38].copy_from_slice(&4u64.to_le_bytes());
        s[0x38..0x40].copy_from_slice(&500u64.to_le_bytes());
        s[0x40] = 0xF6; // -10 => 1024 byte
        s[0x44] = 1;
        s[510] = 0x55;
        s[511] = 0xAA;
        s
    }

    #[test]
    fn parses_valid_sector() {
        let b = BootSector::parse(&sample()).unwrap();
        assert_eq!(b.cluster_size, 4096);
        assert_eq!(b.record_size, 1024);
        assert_eq!(b.index_record_size, 4096);
        assert_eq!(b.total_clusters(), 1000);
        assert_eq!(b.backup_offset(), 8000 * 512);
    }

    #[test]
    fn rejects_bad_fields() {
        for (at, value) in [(3usize, 0u8), (0x0C, 3), (0x0D, 3), (0x40, 0), (511, 0)] {
            let mut s = sample();
            s[at] = value;
            assert!(BootSector::parse(&s).is_err(), "offset {at:#x}");
        }
    }

    #[test]
    fn rejects_overflow_and_out_of_volume() {
        let mut s = sample();
        s[0x28..0x30].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(BootSector::parse(&s).is_err());
        let mut s = sample();
        s[0x30..0x38].copy_from_slice(&1000u64.to_le_bytes());
        assert!(BootSector::parse(&s).is_err());
    }

    #[test]
    fn never_panics_on_short_or_random_input() {
        for len in 0..600usize {
            let buf: Vec<u8> = (0..len).map(|i| (i * 31 + len) as u8).collect();
            let _ = BootSector::parse(&buf);
        }
    }
}
