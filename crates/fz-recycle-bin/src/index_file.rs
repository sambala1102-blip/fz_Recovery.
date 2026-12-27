//! File $I: v1 (Vista đến 8.1) và v2 (Windows 10 trở lên).

use fz_core::{u16_at, u32_at, u64_at, Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexInfo {
    pub version: u64,
    pub size: u64,
    /// FILETIME (100 ns từ 1601-01-01 UTC).
    pub deleted: u64,
    pub path: String,
}

const V1_LEN: usize = 544;
const MAX_UNITS: usize = 32768;

/// Kiểm tra chặt, vì hàm này cũng dùng để nhận diện $I theo nội dung.
pub fn parse(data: &[u8]) -> Result<IndexInfo> {
    const BAD: Error = Error::Invalid("file $I");
    let version = u64_at(data, 0)?;
    let (start, units) = match version {
        1 if data.len() == V1_LEN => (0x18usize, 260usize),
        2 => {
            let n = u32_at(data, 0x18)? as usize;
            if n == 0 || n > MAX_UNITS || data.len() != n.saturating_mul(2).saturating_add(0x1C) {
                return Err(BAD);
            }
            (0x1C, n)
        }
        _ => return Err(BAD),
    };
    let mut path = Vec::new();
    let mut terminated = false;
    for i in 0..units {
        let unit = u16_at(data, i.saturating_mul(2).saturating_add(start))?;
        if unit == 0 {
            terminated = true;
            break;
        }
        path.push(unit);
    }
    let path = String::from_utf16(&path).map_err(|_| BAD)?;
    let mut chars = path.chars();
    let drive = chars.next().is_some_and(|c| c.is_ascii_alphabetic());
    if !terminated || !drive || chars.next() != Some(':') || chars.next() != Some('\\') {
        return Err(BAD);
    }
    Ok(IndexInfo {
        version,
        size: u64_at(data, 8)?,
        deleted: u64_at(data, 0x10)?,
        path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(version: u64, path: &str) -> Vec<u8> {
        let mut units: Vec<u16> = path.encode_utf16().collect();
        units.push(0);
        let mut d = Vec::new();
        for v in [version, 42, 7] {
            d.extend(v.to_le_bytes());
        }
        if version == 2 {
            d.extend((units.len() as u32).to_le_bytes());
        } else {
            units.resize(260, 0);
        }
        d.extend(units.iter().flat_map(|u| u.to_le_bytes()));
        d
    }

    #[test]
    fn parses_both_versions() {
        for version in [1, 2] {
            let info = parse(&build(version, "C:\\Tài liệu\\báo cáo.docx")).unwrap();
            assert_eq!(info.path, "C:\\Tài liệu\\báo cáo.docx");
            assert_eq!((info.size, info.deleted), (42, 7));
        }
    }

    #[test]
    fn rejects_malformed() {
        let good = build(2, "C:\\a");
        assert!(parse(&good[..good.len() - 2]).is_err());
        assert!(parse(&build(3, "C:\\a")).is_err());
        assert!(parse(&build(2, "not a path")).is_err());
        for at in 0..good.len() {
            for v in [0u8, 0xFF] {
                let mut d = good.clone();
                d[at] = v;
                let _ = parse(&d);
            }
        }
    }
}
