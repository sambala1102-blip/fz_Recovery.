//! Attribute $FILE_NAME.

use fz_core::{u16_at, u64_at, u8_at, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileName {
    /// Tham chiếu thư mục cha: 48 bit số record, 16 bit sequence.
    pub parent: u64,
    pub name: String,
    pub namespace: u8,
}

/// Namespace chỉ chứa tên ngắn 8.3.
pub const NAMESPACE_DOS: u8 = 2;

pub fn record_number(reference: u64) -> u64 {
    reference & 0x0000_FFFF_FFFF_FFFF
}

pub fn sequence(reference: u64) -> u16 {
    u16::try_from(reference >> 48).unwrap_or(0)
}

pub fn parse(value: &[u8]) -> Result<FileName> {
    let len = usize::from(u8_at(value, 0x40)?);
    let mut units = Vec::with_capacity(len);
    for i in 0..len {
        units.push(u16_at(value, i.saturating_mul(2).saturating_add(0x42))?);
    }
    Ok(FileName {
        parent: u64_at(value, 0)?,
        namespace: u8_at(value, 0x41)?,
        name: String::from_utf16_lossy(&units),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_name_and_reference() {
        let mut v = vec![0u8; 0x42];
        v[..8].copy_from_slice(&(5u64 | (3 << 48)).to_le_bytes());
        v[0x40] = 2;
        v.extend("ệa".encode_utf16().flat_map(u16::to_le_bytes));
        let n = parse(&v).unwrap();
        assert_eq!((record_number(n.parent), sequence(n.parent)), (5, 3));
        assert_eq!(n.name, "ệa");
        assert!(parse(&v[..v.len() - 1]).is_err());
    }
}
