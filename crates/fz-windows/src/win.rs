//! `Host` trên Windows. Mọi handle tới đĩa mở bằng thư viện chuẩn, không có quyền ghi.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

use fz_core::{Error, Result as FzResult};
use fz_storage::{AlignedReader, SectorDevice, StorageReader};

use crate::sys::{self, Query};
use crate::{
    drop_duplicate_identities, judge_output, parse, Bus, Device, DriveInfo, Host, TrimState,
};

const SHARE_READ_WRITE: u32 = 0x1 | 0x2;
const MAX_DISKS: u32 = 64;

/// Không xin quyền nào: chỉ đủ để hỏi thuộc tính.
fn open_for_query(path: &str) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(0)
        .share_mode(SHARE_READ_WRITE)
        .open(path)
}

/// Quyền duy nhất xin với đĩa nguồn là `GENERIC_READ` (`read(true)`).
/// `FILE_SHARE_WRITE` chỉ cho tiến trình khác tiếp tục ghi, không cấp quyền cho FZ.
fn open_read_only(path: &str) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ_WRITE)
        .open(path)
}

fn disk_path(number: u32) -> String {
    format!(r"\\.\PhysicalDrive{number}")
}

/// Thông tin lấy từ một handle đang mở.
fn describe(handle: &File, number: u32) -> Result<DriveInfo, String> {
    let ask = |what, name: &str| {
        sys::query(handle, what).map_err(|e| format!("không truy vấn được {name}: {e}"))
    };
    let descriptor = parse::descriptor(&ask(Query::DeviceProperty, "thiết bị")?)
        .ok_or("mô tả thiết bị không hợp lệ")?;
    let (geometry_sector, size) = parse::geometry(&ask(Query::Geometry, "hình học đĩa")?)
        .ok_or("hình học đĩa không hợp lệ")?;
    let (logical, physical) = sys::query(handle, Query::AlignmentProperty)
        .ok()
        .and_then(|b| parse::alignment(&b))
        .unwrap_or((geometry_sector, geometry_sector));
    let attributes = sys::query(handle, Query::Attributes)
        .ok()
        .and_then(|b| parse::attributes(&b));
    let identity = if descriptor.serial.is_empty() {
        let device = sys::query(handle, Query::DeviceIdProperty)
            .ok()
            .and_then(|b| parse::device_id(&b))
            .map(|id| format!("mã thiết bị {id}"));
        device.or_else(|| {
            sys::query(handle, Query::Layout)
                .ok()
                .and_then(|b| parse::disk_id(&b))
                .map(|id| format!("mã đĩa {id}"))
        })
    } else {
        Some(format!("serial {}", descriptor.serial))
    };
    Ok(DriveInfo {
        number,
        model: descriptor.model,
        serial: descriptor.serial,
        identity: identity.unwrap_or_default(),
        bus: Bus::from_raw(descriptor.bus),
        removable: descriptor.removable,
        size,
        logical_sector: logical,
        physical_sector: physical,
        offline: attributes.map(|a| a.0),
        read_only: attributes.map(|a| a.1),
        mounts: Vec::new(),
        system: None,
    })
}

/// Các đĩa chứa một volume `\\?\Volume{...}\`.
fn volume_disks(volume: &str) -> Option<Vec<u32>> {
    let handle = open_for_query(volume.trim_end_matches('\\')).ok()?;
    parse::extents(&sys::query(&handle, Query::VolumeExtents).ok()?)
}

/// Đĩa chứa thư mục Windows và đĩa chứa phân vùng khởi động. `None` nếu thiếu một.
fn system_disks(volumes: &[String]) -> Option<Vec<u32>> {
    let windows = sys::windows_directory().ok()?;
    let windows_volume = sys::volume_name(&sys::volume_root(&windows).ok()?).ok()?;
    let mut disks = volume_disks(&windows_volume)?;
    let boot_device = sys::system_partition()?;
    let boot_volume = volumes.iter().find(|v| {
        let name = v.trim_start_matches(r"\\?\").trim_end_matches('\\');
        sys::dos_device(name).is_ok_and(|d| d.eq_ignore_ascii_case(&boot_device))
    })?;
    disks.extend(volume_disks(boot_volume)?);
    (!disks.is_empty()).then_some(disks)
}

struct RawDisk {
    handle: File,
    len: u64,
    info: DriveInfo,
}

impl SectorDevice for RawDisk {
    fn len(&self) -> u64 {
        self.len
    }

    fn sector_size(&self) -> u32 {
        self.info.logical_sector
    }

    fn read_sectors(&self, offset: u64, buf: &mut [u8]) -> FzResult<usize> {
        offset
            .checked_add(buf.len() as u64)
            .filter(|end| *end <= self.len)
            .ok_or(Error::OutOfBounds {
                offset,
                len: buf.len() as u64,
                limit: self.len,
            })?;
        Ok(self.handle.seek_read(buf, offset)?)
    }
}

struct PhysicalDrive(AlignedReader<RawDisk>);

impl StorageReader for PhysicalDrive {
    fn len(&self) -> u64 {
        self.0.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> FzResult<usize> {
        self.0.read_at(offset, buf)
    }
}

impl Device for PhysicalDrive {
    fn still_present(&self) -> bool {
        let disk = self.0.device();
        sys::query(&disk.handle, Query::Length)
            .ok()
            .and_then(|b| parse::length(&b))
            == Some(disk.len)
            && describe(&disk.handle, disk.info.number).is_ok_and(|now| now.same_device(&disk.info))
    }
}

/// Đường dẫn thật của thư mục (đi theo junction, symlink), kể cả khi chưa tạo.
fn resolve(dir: &Path) -> Result<PathBuf, String> {
    let absolute = std::path::absolute(dir).map_err(|e| e.to_string())?;
    if absolute.components().any(|c| c == Component::ParentDir) {
        return Err("đường dẫn không được chứa '..'".into());
    }
    let existing = absolute
        .ancestors()
        .find(|p| p.symlink_metadata().is_ok())
        .ok_or("không có thư mục cha nào tồn tại")?;
    // Link hỏng (đích không tồn tại) làm canonicalize lỗi: từ chối.
    existing
        .canonicalize()
        .map_err(|e| format!("không phân giải được {}: {e}", existing.display()))
}

pub struct WindowsHost;

impl WindowsHost {
    pub fn new() -> Self {
        sys::install_ctrl_c();
        Self
    }
}

impl Default for WindowsHost {
    fn default() -> Self {
        Self::new()
    }
}

impl Host for WindowsHost {
    fn drives(&self) -> Result<Vec<DriveInfo>, String> {
        let volumes = sys::volumes().map_err(|e| format!("không liệt kê được volume: {e}"))?;
        let system = system_disks(&volumes);
        let mounted: Vec<(Vec<u32>, String)> = volumes
            .iter()
            .filter_map(|v| {
                let points = sys::mount_points(v);
                let label = if points.is_empty() {
                    "(volume không có ký tự ổ)".to_string()
                } else {
                    points.join(", ")
                };
                Some((volume_disks(v)?, label))
            })
            .collect();
        let mut drives = Vec::new();
        for number in 0..MAX_DISKS {
            let handle = match open_for_query(&disk_path(number)) {
                Ok(h) => h,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(format!("đĩa {number}: {e}")),
            };
            // Đầu đọc thẻ trống v.v. không trả hình học: bỏ qua.
            let Ok(mut info) = describe(&handle, number) else {
                continue;
            };
            info.mounts = mounted
                .iter()
                .filter(|(disks, _)| disks.contains(&number))
                .map(|(_, label)| label.clone())
                .collect();
            info.system = system.as_ref().map(|s| s.contains(&number));
            drives.push(info);
        }
        drop_duplicate_identities(&mut drives);
        Ok(drives)
    }

    fn open(&self, expected: &DriveInfo, allow_system: bool) -> Result<Box<dyn Device>, String> {
        // Kiểm tra lại từ đầu: số PhysicalDrive có thể đã trỏ sang thiết bị khác.
        let current = self
            .drives()?
            .into_iter()
            .find(|d| d.number == expected.number)
            .ok_or("thiết bị không còn")?;
        if let Some(reason) = current.refusal(allow_system) {
            return Err(format!("từ chối: {reason}"));
        }
        if !current.same_device(expected) {
            return Err("từ chối: thiết bị tại số này đã đổi, hãy liệt kê lại".into());
        }
        let handle = open_read_only(&disk_path(expected.number)).map_err(|e| {
            if e.kind() == io::ErrorKind::PermissionDenied {
                "Windows từ chối: hãy chạy chương trình bằng Run as administrator".to_string()
            } else {
                format!("không mở được thiết bị: {e}")
            }
        })?;
        let info = describe(&handle, expected.number)?;
        if !info.same_device(expected) {
            return Err("từ chối: handle mở ra một thiết bị khác".into());
        }
        let len = sys::query(&handle, Query::Length)
            .ok()
            .and_then(|b| parse::length(&b))
            .ok_or("không đọc được dung lượng từ handle")?;
        if len != info.size {
            return Err(format!(
                "từ chối: hai cách hỏi dung lượng cho kết quả khác nhau ({len} và {})",
                info.size
            ));
        }
        let reader =
            AlignedReader::new(RawDisk { handle, len, info }).map_err(|e| e.to_string())?;
        Ok(Box::new(PhysicalDrive(reader)))
    }

    fn check_output(&self, dir: &Path, source: u32) -> Result<(), String> {
        let real = resolve(dir)?;
        let text = real.to_str().ok_or("đường dẫn không phải Unicode hợp lệ")?;
        if text.starts_with(r"\\?\UNC\") {
            return Err("đường dẫn mạng: không chứng minh được nằm ngoài đĩa nguồn".into());
        }
        let text = text.strip_prefix(r"\\?\").unwrap_or(text);
        let root = sys::volume_root(text).map_err(|e| format!("không tìm được volume: {e}"))?;
        let volume = sys::volume_name(&root).map_err(|e| format!("không tìm được volume: {e}"))?;
        let mut disks = Vec::new();
        for number in volume_disks(&volume).ok_or("volume không cho biết nằm trên đĩa nào")?
        {
            let handle = open_for_query(&disk_path(number)).map_err(|e| e.to_string())?;
            disks.push((number, describe(&handle, number)?.bus));
        }
        judge_output(&disks, source)
    }

    fn trim_state(&self, drive: &DriveInfo) -> TrimState {
        // Đường dẫn đầy đủ để không chạy nhầm chương trình cùng tên.
        let windows = sys::windows_directory().ok().and_then(|dir| {
            let out = std::process::Command::new(format!(r"{dir}\System32\fsutil.exe"))
                .args(["behavior", "query", "DisableDeleteNotify"])
                .output()
                .ok()?;
            parse::delete_notify(&String::from_utf8_lossy(&out.stdout))
        });
        let device = open_for_query(&disk_path(drive.number))
            .ok()
            .and_then(|h| sys::query(&h, Query::TrimProperty).ok())
            .and_then(|b| parse::trim_enabled(&b));
        TrimState { windows, device }
    }

    fn cancelled(&self) -> bool {
        sys::cancelled()
    }

    fn clear_cancel(&self) {
        sys::clear_cancel();
    }

    fn peak_memory(&self) -> Option<u64> {
        sys::peak_memory()
    }
}
