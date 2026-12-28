//! ZIP, gồm DOCX/XLSX/PPTX: kiểm CRC từng entry và đối chiếu central directory.

use fz_integrity::{crc32, inflate::inflate};

use crate::window::{Window, LIMIT};
use crate::{Content, Found, Validation};

const MAX_ENTRIES: usize = 100_000;
/// Giới hạn dữ liệu giải nén của một entry khi kiểm CRC.
const MAX_OUTPUT: usize = 512 << 20;

fn le16(window: &mut Window, at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(window.get(at, 2)?.try_into().ok()?))
}

fn le32(window: &mut Window, at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(window.get(at, 4)?.try_into().ok()?))
}

struct Entry {
    end: usize,
    name: String,
    /// `Some(true)` nếu CRC khớp, `None` nếu không kiểm được (mã hoá, phương pháp lạ).
    crc_ok: Option<bool>,
}

fn entry(window: &mut Window, at: usize) -> Option<Entry> {
    let flags = le16(window, at.checked_add(6)?)?;
    let method = le16(window, at.checked_add(8)?)?;
    let mut crc = le32(window, at.checked_add(14)?)?;
    let mut size = le32(window, at.checked_add(18)?)? as usize;
    let name_len = usize::from(le16(window, at.checked_add(26)?)?);
    let extra_len = usize::from(le16(window, at.checked_add(28)?)?);
    let name_at = at.checked_add(30)?;
    let name = String::from_utf8_lossy(window.get(name_at, name_len)?).into_owned();
    let start = name_at.checked_add(name_len)?.checked_add(extra_len)?;
    let encrypted = flags & 1 != 0;
    let descriptor = flags & 8 != 0;

    let content = if descriptor {
        // Kích thước chưa biết: phải giải nén mới tìm được điểm kết thúc.
        if method != 8 || encrypted {
            return None;
        }
        let mut take = 64 << 10;
        loop {
            let input = window.up_to(start, take)?;
            let short = input.len() < take;
            if let Some((out, used)) = inflate(input, MAX_OUTPUT) {
                size = used;
                break Some(out);
            }
            if short || take >= LIMIT / 4 {
                return None;
            }
            take = take.saturating_mul(2);
        }
    } else {
        None
    };
    let mut end = start.checked_add(size)?;
    if descriptor {
        if le32(window, end)? == 0x0807_4B50 {
            end = end.checked_add(4)?;
        }
        crc = le32(window, end)?;
        end = end.checked_add(12)?;
    }
    let crc_ok = match (content, method, encrypted) {
        (Some(out), ..) => Some(crc32(&out) == crc),
        (None, 0, false) => Some(crc32(window.get(start, size)?) == crc),
        (None, 8, false) => Some(
            inflate(window.get(start, size)?, MAX_OUTPUT).is_some_and(|(o, _)| crc32(&o) == crc),
        ),
        _ => None,
    };
    Some(Entry { end, name, crc_ok })
}

pub(crate) fn carve(window: &mut Window) -> Option<Found> {
    let mut at = 0usize;
    let mut entries = 0usize;
    let mut verified = true;
    let mut extension = "zip";
    while le32(window, at)? == 0x0403_4B50 {
        let e = entry(window, at)?;
        match e.crc_ok {
            Some(true) => {}
            // CRC sai: dữ liệu đã hỏng, không xuất như file tốt.
            Some(false) => return None,
            None => verified = false,
        }
        for (prefix, kind) in [("word/", "docx"), ("xl/", "xlsx"), ("ppt/", "pptx")] {
            if e.name.starts_with(prefix) {
                extension = kind;
            }
        }
        at = e.end;
        entries = entries.checked_add(1)?;
        if entries > MAX_ENTRIES {
            return None;
        }
    }
    let mut listed = 0usize;
    while le32(window, at)? == 0x0201_4B50 {
        let name = usize::from(le16(window, at.checked_add(28)?)?);
        let extra = usize::from(le16(window, at.checked_add(30)?)?);
        let comment = usize::from(le16(window, at.checked_add(32)?)?);
        at = at
            .checked_add(46)?
            .checked_add(name)?
            .checked_add(extra)?
            .checked_add(comment)?;
        listed = listed.checked_add(1)?;
    }
    if le32(window, at)? != 0x0605_4B50 || listed != entries {
        return None;
    }
    let comment = usize::from(le16(window, at.checked_add(20)?)?);
    let end = at.checked_add(22)?.checked_add(comment)?;
    Some(Found {
        extension,
        validation: if verified {
            Validation::Verified
        } else {
            Validation::Structured
        },
        content: Content::Bytes(window.get(0, end)?.to_vec()),
        note: if verified {
            "CRC mọi entry khớp và central directory đầy đủ"
        } else {
            "có entry mã hoá hoặc phương pháp nén chưa kiểm được"
        },
        consumed: end as u64,
    })
}
