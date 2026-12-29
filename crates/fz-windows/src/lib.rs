//! Thiết bị lưu trữ vật lý. Kiểu dữ liệu và quy tắc an toàn dùng được trên mọi
//! hệ điều hành; phần gọi Windows API nằm trong `win` và `sys`.

pub mod parse;

#[cfg(windows)]
mod sys;
#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::WindowsHost;

use std::fmt;
use std::path::Path;

use fz_storage::StorageReader;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bus {
    Sata,
    Nvme,
    Usb,
    Scsi,
    Sas,
    Ata,
    Raid,
    Sd,
    Virtual,
    FileBackedVirtual,
    Spaces,
    Other(u32),
}

impl Bus {
    /// Giá trị `STORAGE_BUS_TYPE`.
    pub fn from_raw(value: u32) -> Self {
        match value {
            1 => Self::Scsi,
            3 => Self::Ata,
            7 => Self::Usb,
            8 => Self::Raid,
            10 => Self::Sas,
            11 => Self::Sata,
            12 | 13 => Self::Sd,
            14 => Self::Virtual,
            15 => Self::FileBackedVirtual,
            16 => Self::Spaces,
            17 => Self::Nvme,
            n => Self::Other(n),
        }
    }

    /// Đĩa ảo có thể nằm trên chính đĩa nguồn mà không chứng minh được điều ngược lại.
    fn is_opaque(self) -> bool {
        matches!(
            self,
            Self::Virtual | Self::FileBackedVirtual | Self::Spaces | Self::Other(_)
        )
    }
}

impl fmt::Display for Bus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Sata => "SATA",
            Self::Nvme => "NVMe",
            Self::Usb => "USB",
            Self::Scsi => "SCSI",
            Self::Sas => "SAS",
            Self::Ata => "ATA",
            Self::Raid => "RAID",
            Self::Sd => "SD/MMC",
            Self::Virtual => "Ảo",
            Self::FileBackedVirtual => "VHD",
            Self::Spaces => "Storage Spaces",
            Self::Other(n) => return write!(f, "Khác({n})"),
        };
        f.write_str(name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveInfo {
    pub number: u32,
    pub model: String,
    pub serial: String,
    pub bus: Bus,
    pub removable: bool,
    pub size: u64,
    pub logical_sector: u32,
    pub physical_sector: u32,
    /// `None`: không truy vấn được.
    pub offline: Option<bool>,
    pub read_only: Option<bool>,
    /// Ký tự ổ, thư mục mount hoặc tên volume nằm trên đĩa này.
    pub mounts: Vec<String>,
    /// `None`: không xác định được, coi như có thể là đĩa hệ thống.
    pub system: Option<bool>,
}

impl DriveInfo {
    /// Cùng một thiết bị vật lý (không xét mount point, trạng thái).
    pub fn same_device(&self, other: &Self) -> bool {
        self.number == other.number
            && self.serial == other.serial
            && self.model == other.model
            && self.size == other.size
            && self.bus == other.bus
            && self.logical_sector == other.logical_sector
    }

    /// Lý do không được mở thiết bị để đọc, nếu có.
    pub fn refusal(&self) -> Option<&'static str> {
        match self.system {
            Some(true) => return Some("đây là đĩa hệ thống"),
            None => return Some("không xác định được đĩa hệ thống"),
            Some(false) => {}
        }
        if self.serial.is_empty() {
            return Some("thiết bị không trả số serial, không nhận dạng chắc chắn được");
        }
        None
    }
}

/// Thiết bị đang mở chỉ đọc.
pub trait Device: StorageReader {
    /// Handle còn nói chuyện được với thiết bị và thiết bị vẫn đúng như lúc mở.
    fn still_present(&self) -> bool;
}

/// Những việc cần hệ điều hành. Chương trình menu chỉ biết giao diện này.
pub trait Host {
    fn drives(&self) -> Result<Vec<DriveInfo>, String>;
    /// Mở chỉ đọc; thất bại nếu thiết bị trên handle không khớp `expected`.
    fn open(&self, expected: &DriveInfo) -> Result<Box<dyn Device>, String>;
    /// Chỉ `Ok` khi chứng minh được `dir` nằm ngoài đĩa `source`.
    fn check_output(&self, dir: &Path, source: u32) -> Result<(), String>;
    fn cancelled(&self) -> bool;
    fn clear_cancel(&self);
    /// Đỉnh bộ nhớ của tiến trình, byte.
    fn peak_memory(&self) -> Option<u64>;
}

/// `disks`: các đĩa vật lý chứa volume của thư mục đích, kèm loại bus.
pub fn judge_output(disks: &[(u32, Bus)], source: u32) -> Result<(), String> {
    if disks.is_empty() {
        return Err("không biết thư mục nằm trên đĩa nào".into());
    }
    for &(disk, bus) in disks {
        if disk == source {
            return Err(format!("thư mục nằm trên chính đĩa nguồn (đĩa {source})"));
        }
        if bus.is_opaque() {
            return Err(format!(
                "thư mục nằm trên đĩa loại {bus}: không chứng minh được nó tách khỏi đĩa nguồn"
            ));
        }
    }
    Ok(())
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
    fn output_must_be_provably_elsewhere() {
        assert!(judge_output(&[(0, Bus::Sata)], 1).is_ok());
        assert!(judge_output(&[(1, Bus::Sata)], 1).is_err());
        assert!(judge_output(&[(0, Bus::Nvme), (1, Bus::Usb)], 1).is_err());
        assert!(judge_output(&[], 1).is_err());
        for bus in [Bus::Spaces, Bus::FileBackedVirtual, Bus::Other(0)] {
            assert!(judge_output(&[(0, bus)], 1).is_err());
        }
    }
}
