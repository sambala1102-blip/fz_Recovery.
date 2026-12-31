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
    /// Dấu nhận dạng dùng để chắc chắn đúng thiết bị: serial, nếu không có thì mã
    /// định danh thiết bị, rồi mã đĩa trong bảng phân vùng. Rỗng: không có.
    pub identity: String,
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
            && self.identity == other.identity
            && self.model == other.model
            && self.size == other.size
            && self.bus == other.bus
            && self.logical_sector == other.logical_sector
    }

    /// Cảnh báo đĩa hệ thống: chỉ mở khi người dùng xác nhận riêng.
    pub fn system_warning(&self) -> Option<&'static str> {
        match self.system {
            Some(true) => Some("đây là đĩa hệ thống"),
            None => Some("không xác định được đĩa hệ thống"),
            Some(false) => None,
        }
    }

    /// Lý do không được mở thiết bị để đọc, nếu có.
    pub fn refusal(&self, allow_system: bool) -> Option<&'static str> {
        if let Some(warning) = self.system_warning().filter(|_| !allow_system) {
            return Some(warning);
        }
        if self.identity.is_empty() {
            return Some(
                "không nhận dạng chắc chắn được (không có serial, mã thiết bị hay mã đĩa \
                 riêng biệt)",
            );
        }
        None
    }
}

/// Hai đĩa đang cắm có cùng dấu nhận dạng (ví dụ đĩa nhân bản) thì dấu đó không
/// còn phân biệt được: bỏ ở cả hai.
pub fn drop_duplicate_identities(drives: &mut [DriveInfo]) {
    let all: Vec<String> = drives.iter().map(|d| d.identity.clone()).collect();
    for drive in drives {
        if all.iter().filter(|i| **i == drive.identity).count() > 1 {
            drive.identity.clear();
        }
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
    /// `allow_system`: người dùng đã xác nhận riêng cho đĩa hệ thống.
    fn open(&self, expected: &DriveInfo, allow_system: bool) -> Result<Box<dyn Device>, String>;
    /// Chỉ `Ok` khi chứng minh được `dir` nằm ngoài đĩa `source`.
    fn check_output(&self, dir: &Path, source: u32) -> Result<(), String>;
    /// Chỉ truy vấn, không đổi cài đặt nào.
    fn trim_state(&self, _drive: &DriveInfo) -> TrimState {
        TrimState::default()
    }
    fn cancelled(&self) -> bool;
    fn clear_cancel(&self);
    /// Đỉnh bộ nhớ của tiến trình, byte.
    fn peak_memory(&self) -> Option<u64>;
}

/// Trạng thái TRIM, chỉ để ghi vào báo cáo. `None`: không truy vấn được.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TrimState {
    /// Cài đặt của Windows cho NTFS (`fsutil behavior query DisableDeleteNotify`).
    pub windows: Option<bool>,
    /// Thiết bị có báo hỗ trợ TRIM không.
    pub device: Option<bool>,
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
    fn duplicate_identity_is_unusable() {
        let drive = |number, identity: &str| DriveInfo {
            number,
            model: String::new(),
            serial: String::new(),
            identity: identity.into(),
            bus: Bus::Usb,
            removable: true,
            size: 1,
            logical_sector: 512,
            physical_sector: 512,
            offline: None,
            read_only: None,
            mounts: Vec::new(),
            system: Some(false),
        };
        let mut drives = [drive(1, "a"), drive(2, "b"), drive(3, "a")];
        drop_duplicate_identities(&mut drives);
        assert!(drives[0].refusal(false).is_some());
        assert!(drives[1].refusal(false).is_none());
        assert!(drives[2].refusal(false).is_some());
    }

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
