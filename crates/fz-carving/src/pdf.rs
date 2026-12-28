//! PDF: tìm %%EOF cuối cùng trước vùng trống. Bằng chứng yếu.

use crate::window::Window;
use crate::{Content, Found, Validation};

const MAX_PDF: usize = 64 << 20;
const BLOCK: usize = 4096;

pub(crate) fn carve(window: &mut Window) -> Option<Found> {
    let mut end = None;
    let mut at = 0usize;
    // Dừng ở khối toàn 0 đầu tiên sau %%EOF, ở file PDF kế tiếp, hoặc ở giới hạn.
    while at < MAX_PDF {
        let Some(block) = window.up_to(at, BLOCK) else {
            break;
        };
        let length = block.len();
        if at > 0 && (block.starts_with(b"%PDF-") || block.iter().all(|&b| b == 0)) {
            break;
        }
        // Lùi 4 byte để không bỏ lỡ dấu nằm vắt qua hai khối.
        let from = at.saturating_sub(4);
        let span = window.get(from, at.saturating_add(length).saturating_sub(from))?;
        if let Some(i) = span.windows(5).rposition(|w| w == b"%%EOF") {
            end = Some(from.checked_add(i)?.checked_add(5)?);
        }
        at = at.checked_add(BLOCK)?;
    }
    let mut end = end?;
    while matches!(window.byte(end), Some(b'\r' | b'\n')) {
        end = end.checked_add(1)?;
    }
    let data = window.get(0, end)?.to_vec();
    // startxref phải trỏ đúng tới bảng xref hoặc một object trong chính đoạn này.
    let target = data
        .windows(9)
        .rposition(|w| w == b"startxref")
        .and_then(|i| data.get(i.checked_add(9)?..))
        .and_then(|tail| {
            std::str::from_utf8(tail)
                .ok()?
                .split_whitespace()
                .next()?
                .parse::<usize>()
                .ok()
        })
        .and_then(|offset| data.get(offset..));
    let linked = target.is_some_and(|t| {
        t.starts_with(b"xref")
            || (t.first().is_some_and(u8::is_ascii_digit)
                && t.get(..32)
                    .is_some_and(|h| h.windows(3).any(|w| w == b"obj")))
    });
    Some(Found {
        extension: "pdf",
        validation: if linked {
            Validation::Structured
        } else {
            Validation::Weak
        },
        content: Content::Bytes(data),
        note: if linked {
            "startxref trỏ đúng; không có checksum"
        } else {
            "chỉ khớp đầu và cuối"
        },
        consumed: end as u64,
    })
}
