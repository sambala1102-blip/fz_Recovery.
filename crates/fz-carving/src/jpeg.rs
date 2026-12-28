//! JPEG: đi theo marker đến EOI. Không có checksum nên chỉ đạt mức `Structured`.

use crate::window::Window;
use crate::{Content, Found, Validation};

/// Vị trí ngay sau marker EOI.
fn end_of_image(window: &mut Window) -> Option<usize> {
    let mut at = 2usize;
    let (mut frame, mut scan) = (false, false);
    loop {
        if window.byte(at)? != 0xFF {
            return None;
        }
        let marker = window.byte(at.checked_add(1)?)?;
        match marker {
            0xFF => at = at.checked_add(1)?,
            0xD9 => return (frame && scan).then_some(at.checked_add(2)?),
            0x01 | 0xD0..=0xD7 => at = at.checked_add(2)?,
            0x00 | 0xD8 => return None,
            _ => {
                let size = window.get(at.checked_add(2)?, 2)?;
                let size = usize::from(u16::from_be_bytes(size.try_into().ok()?));
                if size < 2 {
                    return None;
                }
                frame |= matches!(marker, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF);
                at = at.checked_add(2)?.checked_add(size)?;
                if marker == 0xDA {
                    scan = true;
                    // Dữ liệu entropy: kết thúc ở marker không phải FF00 hay restart.
                    loop {
                        if window.byte(at)? == 0xFF {
                            let next = window.byte(at.checked_add(1)?)?;
                            if next != 0 && next != 0xFF && !(0xD0..=0xD7).contains(&next) {
                                break;
                            }
                        }
                        at = at.checked_add(1)?;
                    }
                }
            }
        }
    }
}

pub(crate) fn carve(window: &mut Window) -> Option<Found> {
    let end = end_of_image(window)?;
    Some(Found {
        extension: "jpg",
        validation: Validation::Structured,
        content: Content::Bytes(window.get(0, end)?.to_vec()),
        note: "cấu trúc marker đầy đủ; không có checksum, ảnh vẫn có thể hỏng",
        consumed: end as u64,
    })
}
