//! MP4/MOV: đi theo các box cấp cao nhất và đối chiếu bảng vị trí chunk với mdat.
//! Chỉ đọc header và moov, nên không giới hạn kích thước video.

use fz_storage::StorageReader;

use crate::{Content, Found, Validation};

const MAX_MOOV: u64 = 64 << 20;
const MAX_BOXES: usize = 100_000;
const TOP: [&[u8; 4]; 13] = [
    b"ftyp", b"moov", b"mdat", b"free", b"skip", b"wide", b"uuid", b"meta", b"moof", b"mfra",
    b"udta", b"pnot", b"sidx",
];

/// (loại, độ dài header, tổng độ dài) của box bắt đầu tại `header`.
fn parse_header(header: &[u8; 16]) -> Option<([u8; 4], u64, u64)> {
    let size = u64::from(u32::from_be_bytes(header.get(..4)?.try_into().ok()?));
    let kind: [u8; 4] = header.get(4..8)?.try_into().ok()?;
    let (head, size) = match size {
        1 => (16, u64::from_be_bytes(header.get(8..16)?.try_into().ok()?)),
        n => (8, n),
    };
    (size >= head).then_some((kind, head, size))
}

/// Mọi vị trí chunk trong stco/co64 (tính từ đầu file).
fn chunk_offsets(data: &[u8], depth: usize, out: &mut Vec<u64>) -> Option<()> {
    if depth > 8 {
        return None;
    }
    let mut at = 0usize;
    while at.checked_add(8)? <= data.len() {
        let mut header = [0u8; 16];
        let have = data.get(at..)?.iter().take(16);
        header.iter_mut().zip(have).for_each(|(d, s)| *d = *s);
        let (kind, head, size) = parse_header(&header)?;
        let end = at.checked_add(usize::try_from(size).ok()?)?;
        let body = data.get(at.checked_add(head as usize)?..end)?;
        match &kind {
            b"trak" | b"mdia" | b"minf" | b"stbl" => {
                chunk_offsets(body, depth.checked_add(1)?, out)?;
            }
            b"stco" | b"co64" => {
                let width = if &kind == b"stco" { 4 } else { 8 };
                let count = u32::from_be_bytes(body.get(4..8)?.try_into().ok()?) as usize;
                let table = body.get(8..8usize.checked_add(count.checked_mul(width)?)?)?;
                for item in table.chunks_exact(width) {
                    out.push(item.iter().fold(0u64, |v, b| (v << 8) | u64::from(*b)));
                }
            }
            _ => {}
        }
        at = end;
    }
    Some(())
}

pub(crate) fn carve(source: &dyn StorageReader, start: u64) -> Option<Found> {
    let mut at = 0u64;
    let mut moov = None;
    let mut data = Vec::new();
    let mut quicktime = false;
    for index in 0..MAX_BOXES {
        let mut header = [0u8; 16];
        let position = start.checked_add(at)?;
        let have = usize::try_from(source.len().saturating_sub(position))
            .unwrap_or(16)
            .min(16);
        if have < 8
            || source
                .read_exact_at(position, header.get_mut(..have)?)
                .is_err()
        {
            break;
        }
        let Some((kind, head, size)) = parse_header(&header) else {
            break;
        };
        // Box lạ hoặc một ftyp thứ hai: đã qua hết file.
        if !TOP.contains(&&kind) || (index > 0 && &kind == b"ftyp") {
            break;
        }
        let end = at.checked_add(size)?;
        if start.checked_add(end)? > source.len() {
            return None;
        }
        match &kind {
            b"ftyp" => quicktime = header.get(8..12) == Some(b"qt  ".as_slice()),
            b"moov" if size <= MAX_MOOV => {
                let mut body = vec![0u8; size.checked_sub(head)? as usize];
                source
                    .read_exact_at(position.checked_add(head)?, &mut body)
                    .ok()?;
                moov = Some(body);
            }
            b"mdat" => data.push((at.checked_add(head)?, end)),
            _ => {}
        }
        at = end;
    }
    let moov = moov?;
    if data.is_empty() {
        return None;
    }
    let mut offsets = Vec::new();
    let parsed = chunk_offsets(&moov, 0, &mut offsets).is_some();
    let inside = parsed
        && !offsets.is_empty()
        && offsets
            .iter()
            .all(|o| data.iter().any(|&(a, b)| (a..b).contains(o)));
    Some(Found {
        extension: if quicktime { "mov" } else { "mp4" },
        validation: if inside {
            Validation::Structured
        } else {
            Validation::Weak
        },
        content: Content::Range {
            offset: start,
            len: at,
        },
        note: if inside {
            "box đầy đủ, bảng chunk nằm trong mdat; không có checksum"
        } else {
            "bảng chunk không khớp mdat: video có thể hỏng"
        },
        consumed: at,
    })
}
