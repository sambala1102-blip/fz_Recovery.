//! Chương trình menu kiểm tra tầng đọc thiết bị vật lý. Không đụng tới dữ liệu nguồn.

#[cfg(windows)]
fn main() {
    let folder = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.join("fz-reports")))
        .unwrap_or_else(|| "fz-reports".into());
    let host = fz_windows::WindowsHost::new();
    let stdin = std::io::stdin();
    let mut app = fz_storage_test::App::new(&host, stdin.lock(), std::io::stdout(), folder);
    if let Err(e) = app.run() {
        eprintln!("lỗi: {e}");
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("fz-storage-test chỉ chạy trên Windows 64-bit");
    std::process::exit(2);
}
