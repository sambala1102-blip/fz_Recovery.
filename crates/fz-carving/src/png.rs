//! PNG: mỗi chunk có CRC, nên xác minh được và ghép được file bị tách làm hai mảnh.

use fz_integrity::crc32;

use fz_core::ContentCheck;

use crate::window::Window;
use crate::{Content, Found, Options, Validation};

const HEADER: usize = 8;
const MAX_CHUNK: usize = 64 << 20;
/// Khoảng hở lớn nhất được thử (số cluster) và tổng số lần thử.
const MAX_GAP: usize = 1024;
const MAX_ATTEMPTS: usize = 20_000;

/// Chunk tại vị trí vật lý `at`: (loại, tổng độ dài kể cả CRC).
fn chunk_header(window: &mut Window, at: usize) -> Option<([u8; 4], usize)> {
    let head = window.get(at, 8)?;
    let len = u32::from_be_bytes(head.get(..4)?.try_into().ok()?) as usize;
    let kind: [u8; 4] = head.get(4..8)?.try_into().ok()?;
    if len > MAX_CHUNK || !kind.iter().all(u8::is_ascii_alphabetic) {
        return None;
    }
    Some((kind, len.checked_add(12)?))
}

fn crc_ok(chunk: &[u8]) -> bool {
    let Some((body, stored)) = chunk.split_last_chunk::<4>() else {
        return false;
    };
    body.get(4..)
        .is_some_and(|b| crc32(b) == u32::from_be_bytes(*stored))
}

/// Đọc các chunk liên tiếp từ vị trí vật lý `at`, nối vào `out`.
/// `Ok` khi gặp IEND; `Err(vị trí)` tại chunk đầu tiên không hợp lệ.
fn walk(window: &mut Window, mut at: usize, out: &mut Vec<u8>) -> Result<usize, usize> {
    loop {
        let Some((kind, total)) = chunk_header(window, at) else {
            return Err(at);
        };
        let Some(chunk) = window.get(at, total) else {
            return Err(at);
        };
        if !crc_ok(chunk) {
            return Err(at);
        }
        out.extend_from_slice(chunk);
        at = at.saturating_add(total);
        if &kind == b"IEND" {
            return Ok(at);
        }
    }
}

/// Tìm đúng một khoảng hở (biên cluster) làm CRC của chunk tại `at` khớp.
fn bridge(window: &mut Window, options: &Options, at: usize) -> Option<(usize, usize)> {
    let cluster = usize::try_from(options.cluster).ok().filter(|&c| c > 0)?;
    let physical = window.start().checked_add(at as u64)?;
    let inside = usize::try_from(
        physical
            .checked_sub(options.origin)?
            .checked_rem(options.cluster)?,
    )
    .ok()?;
    let (_, total) = chunk_header(window, at)?;
    let mut split = at.checked_add(cluster.checked_sub(inside)?)?;
    let mut attempts = 0usize;
    let mut solution = None;
    let mut joined = Vec::new();
    while split < at.checked_add(total)? {
        let head = split.checked_sub(at)?;
        for gap in 1..=MAX_GAP {
            attempts = attempts.saturating_add(1);
            if attempts > MAX_ATTEMPTS {
                return solution;
            }
            let resume = split.checked_add(gap.checked_mul(cluster)?)?;
            joined.clear();
            // Header chunk có thể nằm ở phần đầu; phần sau bị cắt thì đọc sau khoảng hở.
            joined.extend_from_slice(window.get(at, head)?);
            let Some(tail) = window.get(resume, total.checked_sub(head)?) else {
                break;
            };
            joined.extend_from_slice(tail);
            if crc_ok(&joined) {
                // Hơn một lời giải thì không đủ bằng chứng.
                if solution.is_some() {
                    return None;
                }
                solution = Some((split, gap.checked_mul(cluster)?));
            }
        }
        split = split.checked_add(cluster)?;
    }
    solution
}

/// Kiểm một file PNG đã ghi ra dài `len` byte. `Failed` chỉ khi một chunk nằm trọn
/// trong file có CRC sai.
pub(crate) fn check(window: &mut Window, len: usize) -> ContentCheck {
    if window.get(0, HEADER) != Some(b"\x89PNG\r\n\x1a\n".as_slice()) {
        return ContentCheck::NotChecked;
    }
    let mut at = HEADER;
    while let Some((kind, total)) = chunk_header(window, at) {
        if at.saturating_add(total) > len {
            break;
        }
        let Some(chunk) = window.get(at, total) else {
            break;
        };
        if !crc_ok(chunk) {
            return ContentCheck::Failed;
        }
        at = at.saturating_add(total);
        if &kind == b"IEND" {
            return if at == len {
                ContentCheck::Checksum
            } else {
                // Còn byte sau IEND không được CRC nào phủ.
                ContentCheck::Structure
            };
        }
    }
    ContentCheck::NotChecked
}

pub(crate) fn carve(window: &mut Window, options: &Options) -> Option<Found> {
    if chunk_header(window, HEADER)?.0 != *b"IHDR" {
        return None;
    }
    let mut data = window.get(0, HEADER)?.to_vec();
    match walk(window, HEADER, &mut data) {
        Ok(end) => Some(Found {
            extension: "png",
            validation: Validation::Verified,
            content: Content::Bytes(data),
            note: "CRC mọi chunk khớp",
            consumed: end as u64,
        }),
        Err(bad) => {
            let (split, gap) = bridge(window, options, bad)?;
            let head = split.checked_sub(bad)?;
            let (kind, total) = chunk_header(window, bad)?;
            data.extend_from_slice(window.get(bad, head)?);
            data.extend_from_slice(window.get(split.checked_add(gap)?, total.checked_sub(head)?)?);
            if &kind != b"IEND" {
                // Phần còn lại phải liên tục và đúng CRC hoàn toàn.
                walk(window, bad.checked_add(total)?.checked_add(gap)?, &mut data).ok()?;
            }
            Some(Found {
                extension: "png",
                validation: Validation::Verified,
                content: Content::Bytes(data),
                note: "ghép 2 mảnh, CRC mọi chunk khớp",
                consumed: 0,
            })
        }
    }
}
