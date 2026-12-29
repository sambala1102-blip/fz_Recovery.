//! Index $I30 của thư mục: entry đang dùng và entry còn sót trong slack.

use fz_core::{u16_at, u32_at, u64_at, Error, Result};

use crate::name::{self, record_number, FileName};
use crate::record::apply_fixup;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexEntry {
    /// Tham chiếu tới record của file; trong slack có thể đã bị ghi đè.
    pub reference: u64,
    pub file_name: FileName,
    pub size: u64,
    pub is_directory: bool,
    /// Tìm thấy trong phần không còn được index sử dụng.
    pub slack: bool,
}

/// FILETIME của 1980-01-01 và 2100-01-01, dùng để loại dữ liệu rác.
const MIN_TIME: u64 = 119_600_064_000_000_000;
const MAX_TIME: u64 = 157_469_184_000_000_000;
const KEY: usize = 0x10;

/// Entry hợp lệ tại `at`. Mọi entry của thư mục `dir` phải trỏ cha về chính nó.
fn entry_at(buf: &[u8], at: usize, dir: u64) -> Result<IndexEntry> {
    const BAD: Error = Error::Invalid("index entry");
    let key_len = usize::from(u16_at(buf, at.saturating_add(0x0A))?);
    let start = at.saturating_add(KEY);
    let key = buf.get(start..start.saturating_add(key_len)).ok_or(BAD)?;
    let file_name = name::parse(key)?;
    let chars = file_name.name.encode_utf16().count();
    let times_ok = (0..4usize).all(|i| {
        u64_at(key, i.saturating_mul(8).saturating_add(8))
            .is_ok_and(|t| (MIN_TIME..MAX_TIME).contains(&t))
    });
    if chars == 0
        || key_len != chars.saturating_mul(2).saturating_add(0x42)
        || file_name.namespace > 3
        || record_number(file_name.parent) != dir
        || file_name.name.contains(['\0', '/'])
        || !times_ok
    {
        return Err(BAD);
    }
    Ok(IndexEntry {
        reference: u64_at(buf, at)?,
        size: u64_at(key, 0x30)?,
        is_directory: u32_at(key, 0x38)? & 0x1000_0000 != 0,
        file_name,
        slack: false,
    })
}

/// `header` là vị trí index header trong `buf`.
fn walk(buf: &[u8], header: usize, dir: u64, out: &mut Vec<IndexEntry>) -> Result<()> {
    let first = u32_at(buf, header)? as usize;
    let used = u32_at(buf, header.saturating_add(4))? as usize;
    let mut at = header.saturating_add(first);
    let end = header.saturating_add(used).min(buf.len());
    while at.saturating_add(KEY) <= end {
        let len = usize::from(u16_at(buf, at.saturating_add(8))?);
        let last = u16_at(buf, at.saturating_add(0x0C))? & 2 != 0;
        if last || len < KEY || !len.is_multiple_of(8) {
            break;
        }
        if let Ok(entry) = entry_at(buf, at, dir) {
            out.push(entry);
        }
        at = at.saturating_add(len);
    }
    // Slack: dò theo biên 8 byte sau phần đang dùng.
    let mut at = end.next_multiple_of(8);
    while at.saturating_add(KEY) <= buf.len() {
        if let Ok(mut entry) = entry_at(buf, at, dir) {
            entry.slack = true;
            out.push(entry);
        }
        at = at.saturating_add(8);
    }
    Ok(())
}

/// Giá trị của $INDEX_ROOT.
pub fn parse_root(value: &[u8], dir: u64) -> Result<Vec<IndexEntry>> {
    let mut out = Vec::new();
    walk(value, 0x10, dir, &mut out)?;
    Ok(out)
}

/// Một INDX record (chưa áp dụng fixup).
pub fn parse_record(buf: &mut [u8], dir: u64) -> Result<Vec<IndexEntry>> {
    if buf.get(..4) != Some(b"INDX".as_slice()) {
        return Err(Error::Invalid("không có chữ ký INDX"));
    }
    apply_fixup(buf)?;
    let mut out = Vec::new();
    walk(buf, 0x18, dir, &mut out)?;
    Ok(out)
}

/// Như `parse_record` nhưng chưa biết thư mục sở hữu: lấy theo tham chiếu cha của entry đầu.
pub fn parse_orphan_record(buf: &mut [u8]) -> Result<(u64, Vec<IndexEntry>)> {
    if buf.get(..4) != Some(b"INDX".as_slice()) {
        return Err(Error::Invalid("không có chữ ký INDX"));
    }
    apply_fixup(buf)?;
    let first = u32_at(buf, 0x18)? as usize;
    let parent_at = first.saturating_add(0x18).saturating_add(KEY);
    let dir = record_number(u64_at(buf, parent_at)?);
    let mut out = Vec::new();
    walk(buf, 0x18, dir, &mut out)?;
    Ok((dir, out))
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;

    fn entry(name: &str, parent: u64) -> Vec<u8> {
        let units: Vec<u16> = name.encode_utf16().collect();
        let key_len = 0x42 + units.len() * 2;
        let len = (KEY + key_len).next_multiple_of(8);
        let mut e = vec![0u8; len];
        e[..8].copy_from_slice(&40u64.to_le_bytes());
        e[8..10].copy_from_slice(&(len as u16).to_le_bytes());
        e[10..12].copy_from_slice(&(key_len as u16).to_le_bytes());
        e[KEY..KEY + 8].copy_from_slice(&parent.to_le_bytes());
        for i in 0..4 {
            let at = KEY + 8 + i * 8;
            e[at..at + 8].copy_from_slice(&134_000_000_000_000_000u64.to_le_bytes());
        }
        e[KEY + 0x30..KEY + 0x38].copy_from_slice(&123u64.to_le_bytes());
        e[KEY + 0x40] = units.len() as u8;
        for (i, u) in units.iter().enumerate() {
            e[KEY + 0x42 + i * 2..KEY + 0x44 + i * 2].copy_from_slice(&u.to_le_bytes());
        }
        e
    }

    fn root(live: &[u8], slack: &[u8]) -> Vec<u8> {
        let mut v = vec![0u8; 0x20];
        v[0x10] = 0x10;
        v[0x14..0x18].copy_from_slice(&(0x10 + live.len() as u32).to_le_bytes());
        v.extend_from_slice(live);
        v.extend_from_slice(slack);
        v
    }

    #[test]
    fn finds_live_and_slack_entries_of_this_directory_only() {
        let mut slack = entry("đã xóa.txt", 9);
        slack.extend(entry("của thư mục khác", 8));
        let found = parse_root(&root(&entry("còn.txt", 9), &slack), 9).unwrap();
        let got: Vec<_> = found
            .iter()
            .map(|e| (e.file_name.name.as_str(), e.size, e.slack))
            .collect();
        assert_eq!(got, [("còn.txt", 123, false), ("đã xóa.txt", 123, true)]);
    }

    #[test]
    fn never_panics_on_mutated_input() {
        let base = root(&entry("a", 9), &entry("b", 9));
        for at in 0..base.len() {
            for v in [0u8, 7, 0xFF] {
                let mut r = base.clone();
                r[at] = v;
                let _ = parse_root(&r, 9);
                let _ = parse_record(&mut r, 9);
            }
        }
    }
}
