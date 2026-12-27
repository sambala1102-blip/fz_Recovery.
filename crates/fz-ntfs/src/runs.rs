//! Giải mã Data Runs (mapping pairs).

use fz_core::{u8_at, Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub vcn: u64,
    pub clusters: u64,
    /// `None` là sparse run (không chiếm cluster trên đĩa).
    pub lcn: Option<u64>,
}

/// Chặn cấp phát quá mức với dữ liệu hỏng.
const MAX_RUNS: usize = 1 << 20;

/// `first_vcn` là VCN bắt đầu của attribute; mọi LCN phải nằm trong volume.
pub fn decode(data: &[u8], first_vcn: u64, total_clusters: u64) -> Result<Vec<Run>> {
    let mut runs = Vec::new();
    let mut pos = 0usize;
    let mut vcn = first_vcn;
    let mut lcn: i64 = 0;
    loop {
        // Thiếu byte kết thúc 0x00 sẽ thành lỗi ở đây.
        let header = u8_at(data, pos)?;
        if header == 0 {
            return Ok(runs);
        }
        let len_size = usize::from(header & 0x0F);
        let off_size = usize::from(header >> 4);
        if len_size == 0 || len_size > 8 || off_size > 8 {
            return Err(Error::Invalid("header của data run"));
        }
        pos = pos.saturating_add(1);

        let clusters = signed(data, pos, len_size)?;
        let clusters = u64::try_from(clusters)
            .ok()
            .filter(|c| *c > 0)
            .ok_or(Error::Invalid("độ dài run"))?;
        pos = pos.saturating_add(len_size);

        let start = if off_size == 0 {
            None
        } else {
            lcn = lcn
                .checked_add(signed(data, pos, off_size)?)
                .ok_or(Error::Invalid("tràn LCN"))?;
            pos = pos.saturating_add(off_size);
            let start = u64::try_from(lcn).map_err(|_| Error::Invalid("LCN âm"))?;
            if start
                .checked_add(clusters)
                .is_none_or(|end| end > total_clusters)
            {
                return Err(Error::Invalid("run vượt ra ngoài volume"));
            }
            Some(start)
        };

        if runs.len() >= MAX_RUNS {
            return Err(Error::Invalid("quá nhiều data run"));
        }
        runs.push(Run {
            vcn,
            clusters,
            lcn: start,
        });
        vcn = vcn
            .checked_add(clusters)
            .ok_or(Error::Invalid("tràn VCN"))?;
    }
}

/// Số nguyên có dấu little-endian dài 1..=8 byte.
fn signed(data: &[u8], pos: usize, size: usize) -> Result<i64> {
    let mut raw = [0u8; 8];
    for (i, slot) in raw.iter_mut().enumerate().take(size) {
        *slot = u8_at(data, pos.saturating_add(i))?;
    }
    let negative = raw
        .get(size.saturating_sub(1))
        .is_some_and(|b| b & 0x80 != 0);
    if negative {
        raw.iter_mut().skip(size).for_each(|b| *b = 0xFF);
    }
    Ok(i64::from_le_bytes(raw))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(vcn: u64, clusters: u64, lcn: Option<u64>) -> Run {
        Run { vcn, clusters, lcn }
    }

    #[test]
    fn decodes_fragmented_backward_and_sparse() {
        // 4 cluster tại 100; 2 cluster tại 90 (delta -10); 3 cluster sparse.
        let data = [0x11, 4, 100, 0x11, 2, 0xF6, 0x01, 3, 0x00];
        assert_eq!(
            decode(&data, 0, 1000).unwrap(),
            vec![run(0, 4, Some(100)), run(4, 2, Some(90)), run(6, 3, None)]
        );
    }

    #[test]
    fn rejects_malformed() {
        let bad: [&[u8]; 6] = [
            &[],                   // rỗng, không có kết thúc
            &[0x11, 4, 100],       // thiếu kết thúc
            &[0x11, 0, 100, 0],    // dài 0
            &[0x11, 4, 0xFF, 0],   // LCN âm
            &[0x11, 4, 100, 0x10], // header không có độ dài
            &[0x19, 4, 100, 0],    // trường độ dài 9 byte
        ];
        for data in bad {
            assert!(decode(data, 0, 1000).is_err(), "{data:?}");
        }
    }

    #[test]
    fn enforces_volume_boundary() {
        let data = [0x11, 4, 100, 0];
        assert!(decode(&data, 0, 104).is_ok());
        assert!(decode(&data, 0, 103).is_err());
        assert!(decode(&data, u64::MAX, 1000).is_err());
    }
}
