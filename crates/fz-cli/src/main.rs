use std::process::ExitCode;

use fz_core::{Error, Result};
use fz_ntfs::boot::BootSector;
use fz_ntfs::record::{self, Body, ATTR_DATA};
use fz_storage::{ImageReader, StorageReader};

const USAGE: &str = "cách dùng: fz info <image> [--offset <byte đầu volume>]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (path, offset) = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["info", path] => (path, Ok(0)),
        ["info", path, "--offset", n] => (path, n.parse::<u64>()),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    let Ok(offset) = offset else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    match info(path, offset) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("fz: {e}");
            ExitCode::FAILURE
        }
    }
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
