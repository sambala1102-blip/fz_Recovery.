//! Bảng khoảng LBA và trạng thái, rút gọn từ nhật ký.

use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    NotRead,
    Good,
    Slow,
    Failed,
    Skipped,
}

impl State {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::NotRead => "N",
            Self::Good => "G",
            Self::Slow => "S",
            Self::Failed => "F",
            Self::Skipped => "K",
        }
    }

    pub(crate) fn from_code(code: &str) -> Option<Self> {
        Some(match code {
            "N" => Self::NotRead,
            "G" => Self::Good,
            "S" => Self::Slow,
            "F" => Self::Failed,
            "K" => Self::Skipped,
            _ => return None,
        })
    }

    fn has_data(self) -> bool {
        matches!(self, Self::Good | Self::Slow)
    }
}

/// Các khoảng liền nhau phủ kín [0, sectors); khoảng kề nhau cùng trạng thái được gộp.
#[derive(Debug, Clone)]
pub struct SectorMap {
    /// LBA đầu -> trạng thái; khoảng kéo tới khoá kế tiếp.
    starts: BTreeMap<u64, State>,
    sectors: u64,
}

impl SectorMap {
    pub fn new(sectors: u64) -> Self {
        Self {
            starts: BTreeMap::from([(0, State::NotRead)]),
            sectors,
        }
    }

    fn state_at(&self, lba: u64) -> State {
        self.starts
            .range(..=lba)
            .next_back()
            .map_or(State::NotRead, |(_, s)| *s)
    }

    pub fn set(&mut self, lba: u64, count: u64, state: State) {
        let end = lba.saturating_add(count).min(self.sectors);
        if lba >= end {
            return;
        }
        let after = self.state_at(end);
        let inside: Vec<u64> = self.starts.range(lba..=end).map(|(k, _)| *k).collect();
        for key in inside {
            self.starts.remove(&key);
        }
        if lba == 0 || self.state_at(lba) != state {
            self.starts.insert(lba, state);
        }
        if end < self.sectors && after != state {
            self.starts.insert(end, after);
        }
    }

    /// (LBA đầu, số sector, trạng thái), theo thứ tự.
    pub fn ranges(&self) -> Vec<(u64, u64, State)> {
        let ends = self
            .starts
            .keys()
            .skip(1)
            .copied()
            .chain(std::iter::once(self.sectors));
        self.starts
            .iter()
            .zip(ends)
            .map(|((start, state), end)| (*start, end.saturating_sub(*start), *state))
            .collect()
    }

    pub fn count(&self, state: State) -> u64 {
        self.ranges()
            .iter()
            .filter(|r| r.2 == state)
            .fold(0, |sum, r| sum.saturating_add(r.1))
    }

    /// Các khoảng trong [lba, lba+count) còn `NotRead` hoặc `Skipped`.
    pub(crate) fn unread(&self, lba: u64, count: u64) -> Vec<(u64, u64)> {
        let end = lba.saturating_add(count);
        let mut found: Vec<(u64, u64)> = Vec::new();
        for (start, len, state) in self.ranges() {
            if !matches!(state, State::NotRead | State::Skipped) {
                continue;
            }
            let from = start.max(lba);
            let to = start.saturating_add(len).min(end);
            if from >= to {
                continue;
            }
            match found.last_mut() {
                Some(last) if last.0.saturating_add(last.1) == from => {
                    last.1 = last.1.saturating_add(to.saturating_sub(from));
                }
                _ => found.push((from, to.saturating_sub(from))),
            }
        }
        found
    }

    /// Nếu sector `lba` có dữ liệu: LBA ngay sau đoạn có dữ liệu liên tục chứa nó.
    pub fn readable_end(&self, lba: u64) -> Option<u64> {
        if lba >= self.sectors || !self.state_at(lba).has_data() {
            return None;
        }
        Some(
            self.starts
                .range(lba.saturating_add(1)..)
                .find(|(_, s)| !s.has_data())
                .map_or(self.sectors, |(k, _)| *k),
        )
    }

    pub(crate) fn first_readable(&self) -> Option<u64> {
        self.starts
            .iter()
            .find(|(_, s)| s.has_data())
            .map(|(k, _)| *k)
    }
}
