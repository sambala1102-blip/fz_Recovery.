//! Toàn bộ `unsafe` của dự án. Chỉ có lệnh truy vấn; không khai báo hàm ghi nào.
#![allow(unsafe_code)]

use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::Storage::FileSystem::{
    FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetVolumeNameForVolumeMountPointW,
    GetVolumePathNameW, GetVolumePathNamesForVolumeNameW, QueryDosDeviceW,
    IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
};
use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
use windows_sys::Win32::System::Ioctl::{
    IOCTL_DISK_GET_DISK_ATTRIBUTES, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX,
    IOCTL_DISK_GET_DRIVE_LAYOUT_EX, IOCTL_DISK_GET_LENGTH_INFO, IOCTL_STORAGE_QUERY_PROPERTY,
};
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
use windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use windows_sys::Win32::System::IO::DeviceIoControl;

/// Danh sách đóng các mã IOCTL được phép gửi. Mọi mã đều chỉ truy vấn.
#[derive(Clone, Copy)]
pub enum Query {
    DeviceProperty,
    AlignmentProperty,
    DeviceIdProperty,
    TrimProperty,
    Layout,
    Geometry,
    Length,
    Attributes,
    VolumeExtents,
}

/// Trả về phần dữ liệu thiết bị đã ghi vào buffer.
pub fn query(handle: &File, what: Query) -> io::Result<Vec<u8>> {
    // STORAGE_PROPERTY_QUERY { PropertyId, QueryType = 0, AdditionalParameters }.
    let property = |id: u32| {
        let mut input = id.to_le_bytes().to_vec();
        input.resize(12, 0);
        input
    };
    let (code, input) = match what {
        Query::DeviceProperty => (IOCTL_STORAGE_QUERY_PROPERTY, property(0)),
        Query::AlignmentProperty => (IOCTL_STORAGE_QUERY_PROPERTY, property(6)),
        Query::DeviceIdProperty => (IOCTL_STORAGE_QUERY_PROPERTY, property(2)),
        Query::TrimProperty => (IOCTL_STORAGE_QUERY_PROPERTY, property(8)),
        Query::Layout => (IOCTL_DISK_GET_DRIVE_LAYOUT_EX, Vec::new()),
        Query::Geometry => (IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, Vec::new()),
        Query::Length => (IOCTL_DISK_GET_LENGTH_INFO, Vec::new()),
        Query::Attributes => (IOCTL_DISK_GET_DISK_ATTRIBUTES, Vec::new()),
        Query::VolumeExtents => (IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, Vec::new()),
    };
    // Bảng GPT 128 mục cần khoảng 18 KiB.
    let mut output = vec![0u8; 65536];
    let mut written = 0u32;
    // SAFETY: handle còn sống suốt lời gọi; hai buffer đúng độ dài đã khai; gọi
    // đồng bộ (overlapped = null) nên Windows không giữ con trỏ sau khi trả về.
    let ok = unsafe {
        DeviceIoControl(
            handle.as_raw_handle(),
            code,
            if input.is_empty() {
                std::ptr::null()
            } else {
                input.as_ptr().cast()
            },
            input.len() as u32,
            output.as_mut_ptr().cast(),
            output.len() as u32,
            &mut written,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    output.truncate(written as usize);
    Ok(output)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(buf.get(..end).unwrap_or_default())
}

const LONG: usize = 32768;

/// Gốc mount của volume chứa `path`, ví dụ `C:\` hoặc `D:\mount\`.
pub fn volume_root(path: &str) -> io::Result<String> {
    let mut out = vec![0u16; LONG];
    // SAFETY: chuỗi vào kết thúc bằng 0; độ dài buffer ra được khai đúng.
    let ok = unsafe { GetVolumePathNameW(wide(path).as_ptr(), out.as_mut_ptr(), LONG as u32) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(from_wide(&out))
}

/// `\\?\Volume{...}\` của một gốc mount (phải kết thúc bằng `\`).
pub fn volume_name(root: &str) -> io::Result<String> {
    let mut out = vec![0u16; 64];
    // SAFETY: chuỗi vào kết thúc bằng 0; độ dài buffer ra được khai đúng.
    let ok =
        unsafe { GetVolumeNameForVolumeMountPointW(wide(root).as_ptr(), out.as_mut_ptr(), 64) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(from_wide(&out))
}

/// Mọi `\\?\Volume{...}\` hệ thống đang biết.
pub fn volumes() -> io::Result<Vec<String>> {
    let mut name = vec![0u16; 64];
    // SAFETY: độ dài buffer ra được khai đúng.
    let find = unsafe { FindFirstVolumeW(name.as_mut_ptr(), 64) };
    if find == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let mut all = vec![from_wide(&name)];
    // SAFETY: `find` hợp lệ cho tới FindVolumeClose; buffer đúng độ dài.
    while unsafe { FindNextVolumeW(find, name.as_mut_ptr(), 64) } != 0 {
        all.push(from_wide(&name));
    }
    // SAFETY: `find` do FindFirstVolumeW trả về và chỉ đóng một lần.
    unsafe { FindVolumeClose(find) };
    Ok(all)
}

/// Ký tự ổ và thư mục mount của một volume.
pub fn mount_points(volume: &str) -> Vec<String> {
    let mut out = vec![0u16; LONG];
    let mut used = 0u32;
    // SAFETY: chuỗi vào kết thúc bằng 0; độ dài buffer ra được khai đúng.
    let ok = unsafe {
        GetVolumePathNamesForVolumeNameW(
            wide(volume).as_ptr(),
            out.as_mut_ptr(),
            LONG as u32,
            &mut used,
        )
    };
    if ok == 0 {
        return Vec::new();
    }
    out.split(|&c| c == 0)
        .take_while(|s| !s.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

/// `\Device\HarddiskVolumeN` của một tên thiết bị DOS (`Volume{...}`).
pub fn dos_device(name: &str) -> io::Result<String> {
    let mut out = vec![0u16; 1024];
    // SAFETY: chuỗi vào kết thúc bằng 0; độ dài buffer ra được khai đúng.
    let n = unsafe { QueryDosDeviceW(wide(name).as_ptr(), out.as_mut_ptr(), 1024) };
    if n == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(from_wide(&out))
}

pub fn windows_directory() -> io::Result<String> {
    let mut out = vec![0u16; 1024];
    // SAFETY: độ dài buffer ra được khai đúng.
    let n = unsafe { GetSystemWindowsDirectoryW(out.as_mut_ptr(), 1024) };
    if n == 0 || n >= 1024 {
        return Err(io::Error::last_os_error());
    }
    Ok(from_wide(&out))
}

/// Thiết bị của phân vùng hệ thống (chứa trình khởi động), theo registry.
pub fn system_partition() -> Option<String> {
    let mut out = vec![0u16; 1024];
    let mut bytes = 2048u32;
    // SAFETY: các chuỗi kết thúc bằng 0; `bytes` là kích thước thật của buffer.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide("SYSTEM\\Setup").as_ptr(),
            wide("SystemPartition").as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            out.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    (status == 0).then(|| from_wide(&out))
}

pub fn peak_memory() -> Option<u64> {
    let mut counters = PROCESS_MEMORY_COUNTERS::default();
    let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    // SAFETY: handle giả của tiến trình hiện tại; cấu trúc ra đúng kích thước.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) };
    (ok != 0).then_some(counters.PeakWorkingSetSize as u64)
}

static CANCEL: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn on_ctrl(event: u32) -> windows_sys::core::BOOL {
    // 0 = Ctrl+C, 1 = Ctrl+Break. Sự kiện khác (đóng cửa sổ) để mặc định.
    if event <= 1 {
        CANCEL.store(true, Ordering::SeqCst);
        1
    } else {
        0
    }
}

pub fn install_ctrl_c() {
    // SAFETY: hàm xử lý chỉ ghi một biến atomic và sống suốt chương trình.
    unsafe { SetConsoleCtrlHandler(Some(on_ctrl), 1) };
}

pub fn cancelled() -> bool {
    CANCEL.load(Ordering::SeqCst)
}

pub fn clear_cancel() {
    CANCEL.store(false, Ordering::SeqCst);
}
