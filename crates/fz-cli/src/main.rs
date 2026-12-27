use std::path::Path;
use std::process::ExitCode;

use fz_core::{Error, Result};
use fz_ntfs::boot::BootSector;
use fz_ntfs::catalog::{Bitmap, Catalog};
use fz_ntfs::record::{self, Body, ATTR_DATA};
use fz_ntfs::volume::Volume;
use fz_recovery::Target;
use fz_storage::{ImageReader, StorageReader};

const USAGE: &str = "cách dùng:
  fz info <image> [--offset N]
  fz scan-recycle <image> [--offset N]
  fz recover-recycle <image> --output <thư mục> [--offset N]
  fz scan-deleted <image> [--offset N]
  fz recover-deleted <image> --output <thư mục> [--offset N]";

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let Ok(offset) = take_option(&mut args, "--offset").map_or(Ok(0), |v| v.parse::<u64>()) else {
        return usage();
    };
    let output = take_option(&mut args, "--output");
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match (words.as_slice(), &output) {
        (&["info", path], None) => info(path, offset),
        (&["scan-recycle", path], None) => recycle(path, offset, None),
        (&["recover-recycle", path], Some(out)) => recycle(path, offset, Some(Path::new(out))),
        (&["scan-deleted", path], None) => deleted(path, offset, None),
        (&["recover-deleted", path], Some(out)) => deleted(path, offset, Some(Path::new(out))),
        _ => return usage(),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("fz: {e}");
            ExitCode::FAILURE
        }
    }
}

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}

/// Lấy `--name value` ra khỏi danh sách tham số.
fn take_option(args: &mut Vec<String>, name: &str) -> Option<String> {
    let at = args.iter().position(|a| a == name)?;
    let value = args.get(at.saturating_add(1))?.clone();
    args.drain(at..=at.saturating_add(1));
    Some(value)
}

struct Session {
    source: ImageReader,
    offset: u64,
}

impl Session {
    fn with<T>(&self, run: impl FnOnce(&Volume, &Catalog, &Bitmap) -> Result<T>) -> Result<T> {
        let volume = Volume::open(&self.source, self.offset)?;
        let catalog = Catalog::scan(&volume);
        let bitmap = Bitmap::load(&volume, &catalog)?;
        if volume.mft_truncated {
            eprintln!("cảnh báo: chỉ quét được một phần $MFT");
        }
        if catalog.bad_records > 0 {
            eprintln!("cảnh báo: {} MFT record hỏng", catalog.bad_records);
        }
        run(&volume, &catalog, &bitmap)
    }
}

fn open(path: &str, offset: u64) -> Result<Session> {
    Ok(Session {
        source: ImageReader::open(path)?,
        offset,
    })
}

fn save(volume: &Volume, catalog: &Catalog, target: &Target, output: Option<&Path>) {
    let Some(out) = output else { return };
    // Một file lỗi không làm dừng cả đợt khôi phục.
    if let Err(e) = fz_recovery::write_file(volume, catalog, target, out) {
        eprintln!("fz: không ghi được: {e}");
    }
}

fn recycle(path: &str, offset: u64, output: Option<&Path>) -> Result<()> {
    open(path, offset)?.with(|volume, catalog, bitmap| {
        let items = fz_recycle_bin::scan(volume, catalog, bitmap);
        for item in &items {
            println!(
                "{:?}\t{}\t{}\t{}",
                item.status,
                if item.deleted { "deleted" } else { "in-bin" },
                item.original_path.as_deref().unwrap_or("?"),
                item.note
            );
            let target = Target {
                status: item.status,
                content_record: item.content_record,
                original_path: item.original_path.as_deref(),
            };
            save(volume, catalog, &target, output);
        }
        println!("tổng: {} mục", items.len());
        Ok(())
    })
}

fn deleted(path: &str, offset: u64, output: Option<&Path>) -> Result<()> {
    open(path, offset)?.with(|volume, catalog, bitmap| {
        let items = fz_metadata_recovery::scan(volume, catalog, bitmap);
        for item in &items {
            println!(
                "{:?}\t{}\t{}\t{}",
                item.status,
                item.size.map_or("?".to_string(), |s| s.to_string()),
                item.path,
                item.note
            );
            let target = Target {
                status: item.status,
                content_record: item.content_record,
                original_path: Some(&item.path),
            };
            save(volume, catalog, &target, output);
        }
        println!("tổng: {} mục", items.len());
        Ok(())
    })
}

fn read_boot(source: &impl StorageReader, offset: u64) -> Result<BootSector> {
    let mut sector = [0u8; 512];
    source.read_exact_at(offset, &mut sector)?;
    BootSector::parse(&sector)
}

fn info(path: &str, volume: u64) -> Result<()> {
    let source = ImageReader::open(path)?;
    let boot = read_boot(&source, volume)?;
    println!("bytes_per_sector: {}", boot.bytes_per_sector);
    println!("cluster_size: {}", boot.cluster_size);
    println!("total_sectors: {}", boot.total_sectors);
    println!("mft_lcn: {}", boot.mft_lcn);
    println!("mft_mirror_lcn: {}", boot.mft_mirror_lcn);
    println!("record_size: {}", boot.record_size);
    println!("index_record_size: {}", boot.index_record_size);
    println!("serial: {:016X}", boot.serial);

    let backup = volume
        .checked_add(boot.backup_offset())
        .ok_or(Error::Invalid("offset backup"))?;
    match read_boot(&source, backup) {
        Ok(b) if b == boot => println!("backup_boot: khớp"),
        Ok(_) => println!("backup_boot: KHÁC boot sector chính"),
        Err(e) => println!("backup_boot: không đọc được ({e})"),
    }

    // Record 0 mô tả chính $MFT.
    let at = boot
        .mft_lcn
        .checked_mul(u64::from(boot.cluster_size))
        .and_then(|o| o.checked_add(volume))
        .ok_or(Error::Invalid("offset MFT"))?;
    let mut buf = vec![0u8; boot.record_size as usize];
    source.read_exact_at(at, &mut buf)?;
    record::apply_fixup(&mut buf)?;
    let mft = record::parse(&buf)?;
    for attr in &mft.attributes {
        if attr.type_code != ATTR_DATA || attr.named {
            continue;
        }
        if let Body::NonResident { data_size, .. } = attr.body {
            println!("mft_data_size: {data_size}");
            for run in attr.runs(boot.total_clusters())? {
                println!(
                    "mft_run: vcn={} lcn={:?} clusters={}",
                    run.vcn, run.lcn, run.clusters
                );
            }
        }
    }
    Ok(())
}
