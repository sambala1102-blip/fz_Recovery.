//! Đọc các cấu trúc mà IOCTL trả về, từ mảng byte, có kiểm tra biên.

use fz_core::{u32_at, u64_at, u8_at};

#[derive(Debug, PartialEq, Eq)]
pub struct Descriptor {
    pub model: String,
    pub serial: String,
    pub bus: u32,
    pub removable: bool,
}

fn text(buf: &[u8], offset: u32) -> String {
    let Some(rest) = usize::try_from(offset)
        .ok()
        .filter(|o| *o != 0)
        .and_then(|o| buf.get(o..))
    else {
        return String::new();
    };
    let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
    String::from_utf8_lossy(rest.get(..end).unwrap_or_default())
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

/// `STORAGE_DEVICE_DESCRIPTOR`.
pub fn descriptor(buf: &[u8]) -> Option<Descriptor> {
    let vendor = text(buf, u32_at(buf, 12).ok()?);
    let product = text(buf, u32_at(buf, 16).ok()?);
    Some(Descriptor {
        model: format!("{vendor} {product}").trim().to_string(),
        serial: text(buf, u32_at(buf, 24).ok()?),
        bus: u32_at(buf, 28).ok()?,
        removable: u8_at(buf, 10).ok()? != 0,
    })
}

/// `STORAGE_ACCESS_ALIGNMENT_DESCRIPTOR`: (sector logic, sector vật lý).
pub fn alignment(buf: &[u8]) -> Option<(u32, u32)> {
    Some((u32_at(buf, 16).ok()?, u32_at(buf, 20).ok()?))
}

/// `DISK_GEOMETRY_EX`: (byte mỗi sector, dung lượng).
pub fn geometry(buf: &[u8]) -> Option<(u32, u64)> {
    Some((u32_at(buf, 20).ok()?, u64_at(buf, 24).ok()?))
}

/// `GET_LENGTH_INFORMATION`.
pub fn length(buf: &[u8]) -> Option<u64> {
    u64_at(buf, 0).ok()
}

/// `GET_DISK_ATTRIBUTES`: (offline, read-only).
pub fn attributes(buf: &[u8]) -> Option<(bool, bool)> {
    let bits = u64_at(buf, 8).ok()?;
    Some((bits & 1 != 0, bits & 2 != 0))
}

/// `VOLUME_DISK_EXTENTS`: số đĩa của từng extent.
pub fn extents(buf: &[u8]) -> Option<Vec<u32>> {
    let count = usize::try_from(u32_at(buf, 0).ok()?).ok()?;
    if count > 128 {
        return None;
    }
    (0..count)
        .map(|i| u32_at(buf, i.checked_mul(24)?.checked_add(8)?).ok())
        .collect()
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

    #[test]
    fn descriptor_reads_strings_and_bus() {
        let mut b = vec![0u8; 80];
        b[10] = 1;
        b[12..16].copy_from_slice(&40u32.to_le_bytes());
        b[16..20].copy_from_slice(&48u32.to_le_bytes());
        b[24..28].copy_from_slice(&60u32.to_le_bytes());
        b[28..32].copy_from_slice(&7u32.to_le_bytes());
        b[40..46].copy_from_slice(b"ACME  ");
        b[48..55].copy_from_slice(b"Stick 9");
        b[60..68].copy_from_slice(b"  SN123 ");
        let d = descriptor(&b).unwrap();
        assert_eq!(d.model, "ACME Stick 9");
        assert_eq!(d.serial, "SN123");
        assert_eq!((d.bus, d.removable), (7, true));
        assert!(descriptor(&b[..20]).is_none());
    }

    #[test]
    fn extents_are_bounded() {
        let mut b = vec![0u8; 56];
        b[0] = 2;
        b[8] = 1;
        b[32] = 3;
        assert_eq!(extents(&b), Some(vec![1, 3]));
        b[0] = 3;
        assert_eq!(extents(&b), None);
        b[..4].fill(0xFF);
        assert_eq!(extents(&b), None);
    }
}
