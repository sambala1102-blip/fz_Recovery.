//! Đọc dần từ một vị trí trên nguồn, có giới hạn bộ nhớ.

use fz_storage::StorageReader;

/// Kích thước lớn nhất của một file carving được.
pub const LIMIT: usize = 256 << 20;
const STEP: usize = 64 << 10;

pub struct Window<'a> {
    source: &'a dyn StorageReader,
    start: u64,
    buf: Vec<u8>,
}

impl<'a> Window<'a> {
    pub fn new(source: &'a dyn StorageReader, start: u64) -> Self {
        Self {
            source,
            start,
            buf: Vec::new(),
        }
    }

    pub fn source(&self) -> &'a dyn StorageReader {
        self.source
    }

    pub fn start(&self) -> u64 {
        self.start
    }

    /// Byte `[from, from + len)` tính từ vị trí bắt đầu; `None` nếu ngoài nguồn hoặc quá lớn.
    pub fn get(&mut self, from: usize, len: usize) -> Option<&[u8]> {
        let end = from.checked_add(len)?;
        self.fill(end)?;
        self.buf.get(from..end)
    }

    /// Tối đa `len` byte từ `from`; ngắn hơn khi chạm cuối nguồn hoặc giới hạn.
    pub fn up_to(&mut self, from: usize, len: usize) -> Option<&[u8]> {
        let available = usize::try_from(self.source.len().saturating_sub(self.start))
            .unwrap_or(usize::MAX)
            .min(LIMIT);
        let len = len.min(available.checked_sub(from)?);
        if len == 0 {
            return None;
        }
        self.get(from, len)
    }

    /// Đảm bảo đã đọc ít nhất `end` byte.
    fn fill(&mut self, end: usize) -> Option<()> {
        if end > LIMIT {
            return None;
        }
        if end > self.buf.len() {
            let available = usize::try_from(self.source.len().saturating_sub(self.start))
                .unwrap_or(usize::MAX)
                .min(LIMIT);
            if end > available {
                return None;
            }
            // Đọc tăng gấp đôi để tránh quá nhiều lần đọc nhỏ.
            let want = end
                .max(self.buf.len().saturating_mul(2))
                .max(STEP)
                .min(available);
            let have = self.buf.len();
            self.buf.resize(want, 0);
            let at = self.start.checked_add(have as u64)?;
            if self
                .source
                .read_exact_at(at, self.buf.get_mut(have..)?)
                .is_err()
            {
                self.buf.truncate(have);
                return None;
            }
        }
        Some(())
    }

    pub fn byte(&mut self, at: usize) -> Option<u8> {
        self.get(at, 1)?.first().copied()
    }
}
