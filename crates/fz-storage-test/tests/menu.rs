//! Chạy menu với thiết bị giả: cùng đường đi như trên Windows, trừ lời gọi hệ điều hành.
#![allow(
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::panic
)]

use std::cell::Cell;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use fz_core::{Error, Result};
use fz_storage::{AlignedReader, SectorDevice, StorageReader};
use fz_storage_test::App;
use fz_windows::{judge_output, Bus, Device, DriveInfo, Host};

const SIZE: usize = 4 << 20;

fn data() -> Vec<u8> {
    (0..SIZE).map(|i| (i % 241) as u8).collect()
}

struct Fake {
    data: Vec<u8>,
    /// Sector bắt đầu tại đây đọc lỗi.
    bad: Option<u64>,
    /// Thiết bị biến mất khi đọc từ đây trở đi.
    unplug: Option<u64>,
    gone: Rc<Cell<bool>>,
}

impl SectorDevice for Fake {
    fn len(&self) -> u64 {
        self.data.len() as u64
    }
    fn sector_size(&self) -> u32 {
        512
    }
    fn read_sectors(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let end = offset + buf.len() as u64;
        if self.unplug.is_some_and(|at| end > at) {
            self.gone.set(true);
        }
        if self.gone.get() || self.bad.is_some_and(|b| offset < b + 512 && end > b) {
            return Err(Error::Io(std::io::Error::other("lỗi I/O giả")));
        }
        buf.copy_from_slice(&self.data[offset as usize..end as usize]);
        Ok(buf.len())
    }
}

struct Opened(AlignedReader<Fake>);

impl StorageReader for Opened {
    fn len(&self) -> u64 {
        self.0.len()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        self.0.read_at(offset, buf)
    }
}

impl Device for Opened {
    fn still_present(&self) -> bool {
        !self.0.device().gone.get()
    }
}

#[derive(Default)]
struct FakeHost {
    bad: Option<u64>,
    unplug: Option<u64>,
    opened: Cell<u32>,
}

fn drive(number: u32, serial: &str, system: Option<bool>) -> DriveInfo {
    DriveInfo {
        number,
        model: "Giả".into(),
        serial: serial.into(),
        identity: serial.into(),
        bus: Bus::Sata,
        removable: false,
        size: SIZE as u64,
        logical_sector: 512,
        physical_sector: 4096,
        offline: Some(false),
        read_only: Some(false),
        mounts: Vec::new(),
        system,
    }
}

impl Host for FakeHost {
    fn drives(&self) -> std::result::Result<Vec<DriveInfo>, String> {
        Ok(vec![
            drive(0, "SYS", Some(true)),
            drive(1, "TEST", Some(false)),
            drive(2, "", Some(false)),
            drive(3, "UNKNOWN", None),
        ])
    }
    fn open(
        &self,
        expected: &DriveInfo,
        allow_system: bool,
    ) -> std::result::Result<Box<dyn Device>, String> {
        self.opened.set(self.opened.get() + 1);
        assert!(
            expected.number == 1 || (expected.number != 2 && allow_system),
            "chỉ đĩa hợp lệ, hoặc đĩa hệ thống đã xác nhận, mới được mở"
        );
        let fake = Fake {
            data: data(),
            bad: self.bad,
            unplug: self.unplug,
            gone: Rc::default(),
        };
        Ok(Box::new(Opened(
            AlignedReader::new(fake).map_err(|e| e.to_string())?,
        )))
    }
    fn check_output(&self, dir: &Path, source: u32) -> std::result::Result<(), String> {
        let disk = u32::from(dir.ends_with("tren-nguon"));
        judge_output(&[(disk, Bus::Sata)], source)
    }
    fn cancelled(&self) -> bool {
        false
    }
    fn clear_cancel(&self) {}
    fn peak_memory(&self) -> Option<u64> {
        None
    }
}

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("fz-menu-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn run(host: &FakeHost, input: &str, reports: &Path) -> String {
    let mut out = Vec::new();
    App::new(
        host,
        Cursor::new(input.to_string()),
        &mut out,
        reports.to_path_buf(),
    )
    .run()
    .unwrap();
    String::from_utf8(out).unwrap()
}

fn sha(bytes: &[u8]) -> String {
    let mut hash = fz_integrity::Sha256::new();
    hash.update(bytes);
    hash.finish_hex()
}

#[test]
fn bad_input_and_refused_disks_never_open() {
    let host = FakeHost::default();
    let out = run(
        &host,
        "abc\n3\n9\n3\nx\n3\n0\nkhông\n3\n2\n8\n3\nc\n2\n1\n0\n",
        &folder("refuse"),
    );
    assert!(out.contains("Lựa chọn không hợp lệ"));
    assert!(out.contains("Không có đĩa số '9'"));
    assert!(out.contains("đây là đĩa hệ thống"));
    assert!(out.contains("không nhận dạng chắc chắn được"));
    assert!(out.contains("không xác định được đĩa hệ thống"));
    assert_eq!(host.opened.get(), 0);
}

#[test]
fn system_disk_opens_only_after_separate_confirmation() {
    let host = FakeHost::default();
    let out = run(&host, "3\n3\nc\n3\n3\nHETHONG\nc\n0\n", &folder("system"));
    assert!(out.contains("Đã huỷ"));
    assert!(out.contains("Kết quả: PASS"), "{out}");
    assert_eq!(host.opened.get(), 1);
}

#[test]
fn needs_confirmation() {
    let host = FakeHost::default();
    let out = run(&host, "3\n1\nkhông\n0\n", &folder("confirm"));
    assert!(out.contains("Đã huỷ"));
    assert_eq!(host.opened.get(), 0);
}

#[test]
fn every_test_passes_and_writes_a_report() {
    let dir = folder("pass");
    let image = folder("image");
    std::fs::create_dir_all(&image).unwrap();
    // VHD cố định: dữ liệu + chân trang 512 byte.
    let mut bytes = data();
    let mut footer = [0u8; 512];
    footer[..8].copy_from_slice(b"conectix");
    footer[63] = 2;
    bytes.extend_from_slice(&footer);
    let vhd = image.join("a.vhd");
    std::fs::write(&vhd, &bytes).unwrap();

    let host = FakeHost::default();
    let input = format!(
        "3\n1\nc\n4\n1\n\nc\n5\n1\nc\n6\n1\n\nc\n7\n1\nc\n8\n1\nc\n9\n1\n{}\nc\n10\n1\n0\n",
        vhd.display()
    );
    let out = run(&host, &input, &dir);
    assert_eq!(out.matches("Kết quả: PASS").count(), 7 + 1, "{out}");
    assert!(!out.contains("FAIL"), "{out}");
    assert!(out.contains(&sha(&data())));
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 7);
}

#[test]
fn image_difference_is_reported() {
    let image = folder("diff");
    std::fs::create_dir_all(&image).unwrap();
    let mut bytes = data();
    bytes[1_234_567] ^= 1;
    let path = image.join("a.img");
    std::fs::write(&path, &bytes).unwrap();
    let out = run(
        &FakeHost::default(),
        &format!("9\n1\n{}\nc\n0\n", path.display()),
        &folder("diff-reports"),
    );
    assert!(out.contains("Kết quả: FAIL"));
    assert!(out.contains("offset 1234567"), "{out}");
}

#[test]
fn bad_sector_fails_without_a_hash() {
    let host = FakeHost {
        bad: Some(2_000_384),
        ..FakeHost::default()
    };
    let out = run(&host, "8\n1\nc\n0\n", &folder("bad"));
    assert!(out.contains("Kết quả: FAIL"));
    assert!(out.contains("Đã đọc hết"));
    assert!(out.contains("Không đưa SHA-256"));
    let report = std::fs::read_dir(folder_of(&out)).unwrap().next().unwrap();
    let report = std::fs::read_to_string(report.unwrap().path()).unwrap();
    assert!(report.contains("Byte không đọc được: 512"), "{report}");
}

/// Thư mục của báo cáo được in ở cuối bài kiểm tra.
fn folder_of(out: &str) -> PathBuf {
    let line = out
        .lines()
        .find_map(|l| l.strip_prefix("Báo cáo: "))
        .unwrap();
    Path::new(line).parent().unwrap().to_path_buf()
}

#[test]
fn unplugged_device_stops_and_menu_continues() {
    let host = FakeHost {
        unplug: Some(2 << 20),
        ..FakeHost::default()
    };
    let out = run(&host, "7\n1\nc\n1\n0\n", &folder("unplug"));
    assert!(out.contains("Kết quả: FAIL"));
    assert!(out.contains("bị tháo hoặc mất kết nối"), "{out}");
    assert!(out.rfind("Disk 1").unwrap() > out.find("Kết quả: FAIL").unwrap());
}

#[test]
fn report_folder_on_source_is_refused() {
    let base = folder("guard");
    let good = base.join("ngoai");
    let out = run(
        &FakeHost::default(),
        &format!("3\n1\n{}\nc\n0\n", good.display()),
        &base.join("tren-nguon"),
    );
    assert!(out.contains("chính đĩa nguồn"));
    assert!(!base.join("tren-nguon").exists());
    assert_eq!(std::fs::read_dir(good).unwrap().count(), 1);
}

#[test]
fn image_keeps_bad_sector_out_and_is_used_for_recovery() {
    let base = folder("image-bad-sector");
    let reports = base.join("bc");
    let image = base.join("anh").join("usb.img");
    let host = FakeHost {
        bad: Some(1 << 20),
        ..FakeHost::default()
    };
    let out = run(
        &host,
        &format!("12\n1\n{}\nc\n0\n", image.display()),
        &reports,
    );
    assert!(out.contains("XONG, CÓ VÙNG KHÔNG ĐỌC ĐƯỢC"), "{out}");
    assert!(out.contains("Không đọc được: 512 byte"), "{out}");
    let mut expected = data();
    expected[1 << 20..(1 << 20) + 512].fill(0);
    assert_eq!(sha(&std::fs::read(&image).unwrap()), sha(&expected));
    let source = fz_imaging::open(&image).unwrap();
    assert!(source.read_exact_at(1 << 20, &mut [0; 512]).is_err());

    // Đĩa gốc (disk 1, cùng serial) vẫn cắm: ảnh mở được, dữ liệu giả không có NTFS.
    let out = run(
        &FakeHost::default(),
        &format!("13\n{}\n1\n\nc\n0\n", image.display()),
        &reports,
    );
    assert!(out.contains("Còn thiếu trong ảnh: 512 byte"), "{out}");
    assert!(out.contains("Không thấy volume NTFS"), "{out}");
    assert_eq!(host.opened.get(), 1);
}

#[test]
fn image_on_the_source_disk_is_refused() {
    let base = folder("image-guard");
    let image = base.join("tren-nguon").join("a.img");
    let host = FakeHost::default();
    // `check_output` giả coi thư mục "tren-nguon" thuộc đĩa 1.
    let out = run(
        &host,
        &format!("12\n1\n{}\n\n0\n", image.display()),
        &base.join("bc"),
    );
    assert!(out.contains("chính đĩa nguồn"), "{out}");
    assert!(!image.exists());
    assert_eq!(host.opened.get(), 0);
}

#[test]
fn image_menu_needs_a_sector_map() {
    let base = folder("image-plain");
    std::fs::create_dir_all(&base).unwrap();
    let plain = base.join("plain.img");
    std::fs::write(&plain, data()).unwrap();
    let out = run(
        &FakeHost::default(),
        &format!("13\n{}\n0\n", plain.display()),
        &base.join("bc"),
    );
    assert!(out.contains("cần file ảnh kèm file .fzmap"), "{out}");
}

#[test]
fn unknown_source_disk_must_be_named_or_declared_removed() {
    let base = folder("image-unknown");
    let image = base.join("a.img");
    // Đĩa tạo ảnh có serial và model mà lúc phục hồi không đĩa nào trùng.
    let id = fz_imaging::Identity {
        length: SIZE as u64,
        sector: 512,
        physical_sector: 512,
        model: "Khác".into(),
        serial: "KHAC".into(),
    };
    std::fs::create_dir_all(&base).unwrap();
    let source = Opened(
        AlignedReader::new(Fake {
            data: data(),
            bad: None,
            unplug: None,
            gone: Rc::default(),
        })
        .unwrap(),
    );
    fz_imaging::create(&source, &id, &image, &Default::default(), &mut |_, _| true).unwrap();
    let path = image.display();

    let guarded = base.join("tren-nguon");
    let out = run(
        &FakeHost::default(),
        &format!("13\n{path}\n\n0\n"),
        &guarded,
    );
    assert!(out.contains("gõ THAO"), "{out}");
    assert!(!out.contains("Thùng rác (kể cả"), "{out}");
    // Chỉ ra đĩa 1 là đĩa gốc: báo cáo trên đĩa đó bị từ chối.
    let out = run(
        &FakeHost::default(),
        &format!("13\n{path}\n1\n1\n\n\n0\n"),
        &guarded,
    );
    assert!(out.contains("chính đĩa nguồn"), "{out}");
    let out = run(
        &FakeHost::default(),
        &format!("13\n{path}\nTHAO\n1\n\n0\n"),
        &base.join("bc"),
    );
    assert!(out.contains("Không thấy volume NTFS"), "{out}");
}
