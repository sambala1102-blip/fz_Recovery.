//! FILE record: Update Sequence Array (fixup), header và danh sách attribute.

use fz_core::{u16_at, u32_at, u64_at, u8_at, Error, Result, Times};

use crate::runs::{self, Run};

/// NTFS áp dụng fixup theo bước 512 byte, kể cả khi sector là 4096 byte.
const STRIDE: usize = 512;

pub const ATTR_STANDARD_INFORMATION: u32 = 0x10;
pub const ATTR_FILE_NAME: u32 = 0x30;
pub const ATTR_DATA: u32 = 0x80;
pub const ATTR_INDEX_ROOT: u32 = 0x90;
pub const ATTR_INDEX_ALLOCATION: u32 = 0xA0;

/// Kiểm tra toàn bộ rồi mới sửa buffer, nên khi lỗi buffer giữ nguyên.
pub fn apply_fixup(buf: &mut [u8]) -> Result<()> {
    const BAD: Error = Error::Invalid("update sequence array");
    let usa = usize::from(u16_at(buf, 4)?);
    let count = usize::from(u16_at(buf, 6)?);
    let sectors = buf.len() / STRIDE;
    let usa_end = count.saturating_mul(2).saturating_add(usa);
    if !buf.len().is_multiple_of(STRIDE)
        || sectors == 0
        || count != sectors.saturating_add(1)
        || usa < 8
        || usa_end > STRIDE - 2
    {
        return Err(BAD);
    }
    let usn = u16_at(buf, usa)?;
    let mut saved = Vec::with_capacity(sectors);
    for i in 1..count {
        let tail = i.saturating_mul(STRIDE).saturating_sub(2);
        if u16_at(buf, tail)? != usn {
            return Err(Error::Invalid("fixup không khớp (record ghi dở hoặc hỏng)"));
        }
        let entry = i.saturating_mul(2).saturating_add(usa);
        saved.push((tail, u16_at(buf, entry)?));
    }
    for (tail, value) in saved {
        let end = tail.saturating_add(2);
        buf.get_mut(tail..end)
            .ok_or(BAD)?
            .copy_from_slice(&value.to_le_bytes());
    }
    Ok(())
}

#[derive(Debug)]
pub struct Attribute<'a> {
    pub type_code: u32,
    /// Attribute có tên (ví dụ alternate data stream).
    pub named: bool,
    /// Tên attribute (UTF-16LE), rỗng nếu không có.
    pub name: &'a [u8],
    pub flags: u16,
    pub body: Body<'a>,
}

#[derive(Debug)]
pub enum Body<'a> {
    Resident(&'a [u8]),
    NonResident {
        first_vcn: u64,
        /// log2 số cluster của một đơn vị nén (0: không nén).
        compression_unit: u8,
        allocated_size: u64,
        data_size: u64,
        initialized_size: u64,
        mapping: &'a [u8],
    },
}

impl Record<'_> {
    /// Thời gian tạo và sửa đổi từ $STANDARD_INFORMATION.
    pub fn times(&self) -> Option<Times> {
        self.attributes.iter().find_map(|a| match a.body {
            Body::Resident(v) if a.type_code == ATTR_STANDARD_INFORMATION => Some(Times {
                created: u64_at(v, 0).ok()?,
                modified: u64_at(v, 8).ok()?,
            }),
            _ => None,
        })
    }
}

impl Attribute<'_> {
    /// Số cluster của một đơn vị nén; 0 nếu không nén. Lỗi nếu mã hoá hoặc kiểu nén lạ.
    pub fn compression(&self, cluster_size: u32) -> Result<u32> {
        if self.flags & 0x4000 != 0 {
            return Err(Error::Invalid("file mã hoá EFS chưa hỗ trợ"));
        }
        let Body::NonResident {
            compression_unit, ..
        } = self.body
        else {
            return Ok(0);
        };
        match self.flags & 0x00FF {
            0 => Ok(0),
            // NTFS chỉ nén LZNT1 với cluster tối đa 4 KiB, đơn vị 16 cluster.
            1 if cluster_size <= 4096 && compression_unit == 4 => Ok(16),
            _ => Err(Error::Invalid("kiểu nén chưa hỗ trợ")),
        }
    }

    pub fn runs(&self, total_clusters: u64) -> Result<Vec<Run>> {
        match self.body {
            Body::NonResident {
                first_vcn, mapping, ..
            } => runs::decode(mapping, first_vcn, total_clusters),
            Body::Resident(_) => Err(Error::Invalid("attribute resident không có data run")),
        }
    }
}

#[derive(Debug)]
pub struct Record<'a> {
    pub sequence: u16,
    pub in_use: bool,
    pub is_directory: bool,
    /// Tham chiếu tới base record (0 nếu chính nó là base).
    pub base: u64,
    pub attributes: Vec<Attribute<'a>>,
}

/// `buf` phải đã qua `apply_fixup`.
pub fn parse(buf: &[u8]) -> Result<Record<'_>> {
    if buf.get(..4) != Some(b"FILE".as_slice()) {
        return Err(Error::Invalid("không có chữ ký FILE"));
    }
    let flags = u16_at(buf, 0x16)?;
    let used = u32_at(buf, 0x18)? as usize;
    let data = buf
        .get(..used)
        .ok_or(Error::Invalid("used size lớn hơn record"))?;

    let mut attributes = Vec::new();
    let mut pos = usize::from(u16_at(buf, 0x14)?);
    loop {
        let type_code = u32_at(data, pos)?;
        if type_code == 0xFFFF_FFFF {
            break;
        }
        let len = u32_at(data, pos.saturating_add(4))? as usize;
        // len >= 24 bảo đảm vòng lặp luôn tiến.
        if len < 24 || !len.is_multiple_of(8) {
            return Err(Error::Invalid("độ dài attribute"));
        }
        let end = pos.checked_add(len).ok_or(Error::Invalid("attribute"))?;
        let a = data
            .get(pos..end)
            .ok_or(Error::Invalid("attribute vượt record"))?;
        let body = match u8_at(a, 8)? {
            0 => {
                let size = u32_at(a, 0x10)? as usize;
                let start = usize::from(u16_at(a, 0x14)?);
                let value = start
                    .checked_add(size)
                    .and_then(|e| a.get(start..e))
                    .ok_or(Error::Invalid("giá trị resident"))?;
                Body::Resident(value)
            }
            1 => Body::NonResident {
                first_vcn: u64_at(a, 0x10)?,
                compression_unit: u8_at(a, 0x22)?,
                allocated_size: u64_at(a, 0x28)?,
                data_size: u64_at(a, 0x30)?,
                initialized_size: u64_at(a, 0x38)?,
                mapping: a
                    .get(usize::from(u16_at(a, 0x20)?)..)
                    .ok_or(Error::Invalid("mapping offset"))?,
            },
            _ => return Err(Error::Invalid("cờ non-resident")),
        };
        let name_length = usize::from(u8_at(a, 9)?).saturating_mul(2);
        let name_start = usize::from(u16_at(a, 0x0A)?);
        attributes.push(Attribute {
            type_code,
            named: name_length != 0,
            name: if name_length == 0 {
                &[]
            } else {
                name_start
                    .checked_add(name_length)
                    .and_then(|end| a.get(name_start..end))
                    .ok_or(Error::Invalid("tên attribute"))?
            },
            flags: u16_at(a, 0x0C)?,
            body,
        });
        pos = end;
    }

    Ok(Record {
        sequence: u16_at(buf, 0x10)?,
        in_use: flags & 1 != 0,
        is_directory: flags & 2 != 0,
        base: u64_at(buf, 0x20)?,
        attributes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw() -> Vec<u8> {
        let mut r = vec![0u8; 1024];
        r[..4].copy_from_slice(b"FILE");
        r[4] = 48; // vị trí USA
        r[6] = 3; // USN + 2 sector
        r[48] = 7; // USN
        r[50] = 0xAA;
        r[52] = 0xBB;
        r[510] = 7;
        r[1022] = 7;
        r
    }

    #[test]
    fn fixup_restores_sector_tails() {
        let mut r = raw();
        apply_fixup(&mut r).unwrap();
        assert_eq!((r[510], r[1022]), (0xAA, 0xBB));
    }

    #[test]
    fn torn_record_is_rejected_and_untouched() {
        let mut r = raw();
        r[1022] = 8;
        let before = r.clone();
        assert!(apply_fixup(&mut r).is_err());
        assert_eq!(r, before);
    }

    #[test]
    fn zero_length_attribute_does_not_loop() {
        let mut r = vec![0u8; 1024];
        r[..4].copy_from_slice(b"FILE");
        r[0x14] = 56;
        r[0x18..0x1C].copy_from_slice(&128u32.to_le_bytes());
        r[56] = 0x80;
        assert!(parse(&r).is_err());
    }

    #[test]
    fn never_panics_on_mutated_input() {
        let mut base = raw();
        apply_fixup(&mut base).unwrap();
        for at in 0..base.len() {
            for value in [0u8, 1, 0x7F, 0xFF] {
                let mut r = base.clone();
                r[at] = value;
                let _ = parse(&r);
                let _ = apply_fixup(&mut r);
            }
        }
    }
}
