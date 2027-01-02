use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};

use fz_carving::Options;
use fz_core::{ContentCheck, Error, Evidence, Result, Status, Times};
use fz_metadata_recovery::DeletedFile;
use fz_ntfs::boot::BootSector;
use fz_ntfs::catalog::{Bitmap, Catalog};
use fz_ntfs::record::{self, Body, ATTR_DATA};
use fz_ntfs::volume::Volume;
use fz_recovery::{Report, Target, Written};
use fz_storage::{CachedReader, ImageReader, StorageReader};

const USAGE: &str = "cách dùng:
  fz info <image> [--offset N]
  fz carve <image> [--output <thư mục>] [--free-only] [--offset N]
  fz scan-partitions <image>
  fz scan-remnants <image>
  fz recover-remnants <image> --output <thư mục>
  fz scan-volume <image> [--offset N]
  fz recover-volume <image> --output <thư mục> [--offset N]
  fz scan-recycle <image> [--offset N]
  fz recover-recycle <image> --output <thư mục> [--offset N]
  fz scan-deleted <image> [--offset N]
  fz recover-deleted <image> --output <thư mục> [--offset N]
(các lệnh scan/recover nhận thêm --boot-at N: đọc boot sector từ bản backup)";

/// Số mục không ghi được; khác 0 thì chương trình phải báo thất bại.
static FAILED: AtomicU64 = AtomicU64::new(0);
/// Số file ghi ra mà toàn byte 0.
static ZEROED: AtomicU64 = AtomicU64::new(0);

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let Ok(offset) = take_option(&mut args, "--offset").map_or(Ok(0), |v| v.parse::<u64>()) else {
        return usage();
    };
    let Ok(boot_at) = take_option(&mut args, "--boot-at")
        .map(|v| v.parse::<u64>())
        .transpose()
    else {
        return usage();
    };
    let at = Location { offset, boot_at };
    let output = take_option(&mut args, "--output");
    let free_only = args.iter().any(|a| a == "--free-only");
    args.retain(|a| a != "--free-only");
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match (words.as_slice(), &output) {
        (&["info", path], None) => info(path, offset),
        (&["carve", path], out) => carve(path, at, free_only, out.as_deref().map(Path::new)),
        (&["scan-partitions", path], None) => partitions(path),
        (&["scan-remnants", path], None) => remnants(path, None),
        (&["recover-remnants", path], Some(out)) => remnants(path, Some(Path::new(out))),
        (&["scan-recycle", path], None) => recycle(path, at, None),
        (&["recover-recycle", path], Some(out)) => recycle(path, at, Some(Path::new(out))),
        (&["scan-deleted", path], None) => files(path, at, fz_metadata_recovery::scan, None),
        (&["recover-deleted", path], Some(out)) => {
            files(path, at, fz_metadata_recovery::scan, Some(Path::new(out)))
        }
        (&["scan-volume", path], None) => files(path, at, fz_metadata_recovery::live_files, None),
        (&["recover-volume", path], Some(out)) => files(
            path,
            at,
            fz_metadata_recovery::live_files,
            Some(Path::new(out)),
        ),
        _ => return usage(),
    };
    match result {
        Ok(()) => finish(),
        Err(e) => {
            eprintln!("fz: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Lệnh đã chạy hết: tổng kết cảnh báo và chọn mã thoát.
fn finish() -> ExitCode {
    let zeroed = ZEROED.load(Ordering::Relaxed);
    if zeroed > 0 {
        eprintln!(
            "cảnh báo: {zeroed} file ghi ra TOÀN SỐ 0, nhiều khả năng dữ liệu đã bị TRIM hoặc ghi đè"
        );
    }
    let failed = FAILED.load(Ordering::Relaxed);
    if failed > 0 {
        eprintln!("fz: {failed} lỗi ghi, kết quả KHÔNG đầy đủ (xem fz-report.csv)");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}

/// Mở nguồn chỉ đọc, có đệm cho các lần đọc nhỏ.
fn open_source(path: &str) -> Result<CachedReader<ImageReader>> {
    Ok(CachedReader::new(ImageReader::open(path)?))
}

/// Lấy `--name value` ra khỏi danh sách tham số.
fn take_option(args: &mut Vec<String>, name: &str) -> Option<String> {
    let at = args.iter().position(|a| a == name)?;
    let value = args.get(at.saturating_add(1))?.clone();
    args.drain(at..=at.saturating_add(1));
    Some(value)
}

struct Session {
    source: CachedReader<ImageReader>,
    offset: u64,
    boot_at: Option<u64>,
}

impl Session {
    fn with<T>(&self, run: impl FnOnce(&Volume, &Catalog, &Bitmap) -> Result<T>) -> Result<T> {
        let volume = match self.boot_at {
            None => Volume::open(&self.source, self.offset)?,
            Some(at) => Volume::open_with(&self.source, self.offset, read_boot(&self.source, at)?)?,
        };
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

fn open(path: &str, at: Location) -> Result<Session> {
    Ok(Session {
        source: open_source(path)?,
        offset: at.offset,
        boot_at: at.boot_at,
    })
}

/// Vị trí volume trong nguồn.
#[derive(Clone, Copy)]
struct Location {
    offset: u64,
    /// Đọc boot sector ở đây thay vì tại `offset`.
    boot_at: Option<u64>,
}

fn remnants(path: &str, output: Option<&Path>) -> Result<()> {
    let source = open_source(path)?;
    let mut report = fz_partition_recovery::remnant::scan(&source, &mut |done, total| {
        eprint!("\rđã quét {}/{} MiB", done >> 20, total >> 20);
    })?;
    eprintln!();
    warn_unreadable(report.unreadable);
    if report.skipped_records > 0 {
        eprintln!(
            "cảnh báo: vượt trần, {} MFT record CHƯA được xét: kết quả không đầy đủ",
            report.skipped_records
        );
    }
    for start in &report.current_volumes {
        println!("volume đang mở được tại offset {start}: dùng scan-volume / scan-deleted");
    }
    let matched = fz_partition_recovery::content::match_names(&source, &mut report.filesystems);
    if matched > 0 {
        eprintln!("ghép thêm {matched} file theo kích thước và loại (Unverified)");
    }
    let mut csv = report_in(output)?;
    for (i, fs) in report.filesystems.iter().enumerate() {
        match &fs.geometry {
            Some(g) => println!(
                "fs{i}\toffset={}\tcluster={}\t{}",
                g.start,
                g.cluster_size,
                if g.verified {
                    "đã kiểm bằng INDX"
                } else {
                    "giả định theo boot sector"
                }
            ),
            None => println!("fs{i}\tchưa xác định được vị trí volume"),
        }
        let volume = fs.volume(&source);
        for f in &fs.files {
            let write = || {
                let Some(out) = output else { return Ok(None) };
                // Mỗi filesystem một thư mục riêng, không trộn.
                let out = out.join(format!("fs{i}"));
                if let Some(content) = &f.carved {
                    // Thư mục riêng: không để lẫn với file có metadata.
                    let dir = out.join("unverified_content");
                    let written =
                        fz_recovery::write_new(&dir, &f.path, |w| content.write_to(&source, w))?;
                    if let Some(times) = f.times {
                        fz_recovery::restore_times(&written.path, times);
                    }
                    return Ok(Some(written));
                }
                let (Some(volume), Some(data)) = (&volume, &f.data) else {
                    return Ok(None);
                };
                let assessment = (f.status, f.evidence);
                fz_recovery::write_mapped(volume, data, assessment, &f.path, f.times, &out)
            };
            let status = record(
                &mut csv,
                f.status,
                f.evidence,
                &f.path,
                f.note,
                (f.times, None),
                write,
            );
            println!(
                "{status:?}\t{}\t{}\t{}",
                f.size.map_or("?".to_string(), |s| s.to_string()),
                f.path,
                f.note
            );
        }
    }
    let total: usize = report.filesystems.iter().map(|f| f.files.len()).sum();
    println!("tổng: {total} file còn sót");
    let readable = report
        .filesystems
        .iter()
        .flat_map(|f| &f.files)
        .filter(|f| f.data.is_some() || f.carved.is_some())
        .count();
    if readable < total || total == 0 {
        eprintln!(
            "gợi ý: một phần record cũ đã bị format ghi đè. Nếu nguồn là HDD, thử `fz carve` để tìm nội dung theo định dạng. \
             SSD hoặc ổ ảo có TRIM: dữ liệu đã xoá thường không còn đọc được."
        );
    }
    Ok(())
}

fn carve(path: &str, at: Location, free_only: bool, output: Option<&Path>) -> Result<()> {
    let source = open_source(path)?;
    let mut options = Options {
        cluster: 4096,
        origin: at.offset,
        skip: Vec::new(),
    };
    if free_only {
        open(path, at)?.with(|volume, _, bitmap| {
            options.cluster = u64::from(volume.boot.cluster_size);
            options.skip = allocated_ranges(volume, bitmap, at.offset);
            Ok(())
        })?;
    }
    let mut report = report_in(output)?;
    let mut count = 0u64;
    let unreadable = fz_carving::carve(&source, &options, &mut |found| {
        count = count.saturating_add(1);
        let name = format!("{:012}.{}", found.offset, found.extension);
        println!(
            "{:?}\t{}\t{}\t{}",
            found.validation,
            found.content.len(),
            name,
            found.note
        );
        record(
            &mut report,
            Status::ContentOnly,
            Evidence::default(),
            &name,
            found.note,
            (None, None),
            || {
                let Some(out) = output else { return Ok(None) };
                let dir = out.join(format!("{:?}", found.validation).to_lowercase());
                fz_recovery::write_new(&dir, &name, |w| found.content.write_to(&source, w))
                    .map(Some)
            },
        );
    });
    warn_unreadable(unreadable);
    println!("tổng: {count} ứng viên");
    Ok(())
}

fn warn_unreadable(bytes: u64) {
    if bytes > 0 {
        eprintln!("cảnh báo: {bytes} byte của nguồn không đọc được, kết quả có thể thiếu");
    }
}

/// Các khoảng byte đang được volume cấp phát, đã gộp.
fn allocated_ranges(volume: &Volume, bitmap: &Bitmap, start: u64) -> Vec<(u64, u64)> {
    let cluster = u64::from(volume.boot.cluster_size);
    let mut ranges: Vec<(u64, u64)> = Vec::new();
    for c in (0..volume.boot.total_clusters()).filter(|&c| bitmap.is_set(c)) {
        let from = c.saturating_mul(cluster).saturating_add(start);
        let to = from.saturating_add(cluster);
        match ranges.last_mut() {
            Some(last) if last.1 == from => last.1 = to,
            _ => ranges.push((from, to)),
        }
    }
    ranges
}

fn partitions(path: &str) -> Result<()> {
    let source = open_source(path)?;
    let report = fz_partition_recovery::scan(&source, &mut |done, total| {
        eprint!("\rđã quét {}/{} MiB", done >> 20, total >> 20);
    })?;
    eprintln!();
    warn_unreadable(report.unreadable);
    println!("Bảng phân vùng hiện tại:");
    for p in &report.table {
        println!(
            "  {}\toffset={}\tsize={}\t{}",
            p.scheme, p.start, p.size, p.kind
        );
    }
    println!("Ứng viên NTFS:");
    for (i, c) in report.candidates.iter().enumerate() {
        println!(
            "  #{i}\toffset={}\tsize={}\tserial={:016X}\t{:?}\t{}",
            c.start,
            c.size(),
            c.boot.serial,
            c.level(),
            c.evidence()
        );
        match c.boot_at() {
            Some(at) if at == c.start => println!("      dùng: --offset {}", c.start),
            Some(at) => println!("      dùng: --offset {} --boot-at {at}", c.start),
            None => {}
        }
    }
    Ok(())
}

/// (thời gian tạo/sửa, thời gian xoá) đưa vào báo cáo.
type Stamp = (Option<Times>, Option<u64>);

fn times_of(catalog: &Catalog, record: Option<u64>) -> Option<Times> {
    record
        .and_then(|r| catalog.entries.get(&r))
        .and_then(|e| e.times)
}

fn report_in(output: Option<&Path>) -> Result<Option<Report>> {
    output.map(Report::create).transpose()
}

/// In lỗi ghi nhưng không dừng cả đợt; mọi mục đều được đưa vào báo cáo.
/// Trả về trạng thái cuối cùng (sau khi đọc nội dung, nếu có ghi ra).
fn record(
    report: &mut Option<Report>,
    status: Status,
    evidence: Evidence,
    path: &str,
    note: &str,
    stamp: Stamp,
    write: impl FnOnce() -> Result<Option<Written>>,
) -> Status {
    let Some(report) = report else { return status };
    let mut status = status;
    let (written, mut note) = match write() {
        Ok(w) => (w, note.to_string()),
        Err(e) => {
            if matches!(e, Error::Invalid(m) if m == fz_recovery::NOTHING_READ) {
                status = Status::MetadataOnly;
            }
            FAILED.fetch_add(1, Ordering::Relaxed);
            eprintln!("fz: không ghi được {path}: {e}");
            (None, format!("{note}; lỗi ghi: {e}"))
        }
    };
    if let Some(w) = &written {
        status = w.status.unwrap_or(status);
        if w.all_zero {
            ZEROED.fetch_add(1, Ordering::Relaxed);
            note = format!("{note}; nội dung toàn số 0");
        }
        if w.content == ContentCheck::Failed {
            note = format!("{note}; checksum của file không khớp");
        }
        if w.misplaced {
            FAILED.fetch_add(1, Ordering::Relaxed);
            note = format!("{note}; không chuyển được sang thư mục đúng trạng thái");
        }
        if !w.lost.is_empty() {
            FAILED.fetch_add(1, Ordering::Relaxed);
            eprintln!("fz: {path}: có vùng không đọc được, đã ghi 0 vào file");
            note = format!("{note}; có vùng không đọc được, đã ghi 0");
        }
    }
    if let Err(e) = report.add(
        status,
        evidence,
        path,
        written.as_ref(),
        stamp.0,
        stamp.1,
        &note,
    ) {
        FAILED.fetch_add(1, Ordering::Relaxed);
        eprintln!("fz: không ghi được báo cáo: {e}");
    }
    status
}

fn recycle(path: &str, at: Location, output: Option<&Path>) -> Result<()> {
    open(path, at)?.with(|volume, catalog, bitmap| {
        let items = fz_recycle_bin::scan(volume, catalog, bitmap);
        let mut report = report_in(output)?;
        for item in &items {
            let original = item.original_path.as_deref();
            let target = Target {
                status: item.status,
                content_record: item.content_record,
                original_path: original,
                evidence: item.evidence,
            };
            let status = record(
                &mut report,
                item.status,
                item.evidence,
                original.unwrap_or("?"),
                item.note,
                (
                    times_of(catalog, item.content_record),
                    item.info.as_ref().map(|i| i.deleted),
                ),
                || {
                    let out = output.unwrap_or(Path::new(""));
                    fz_recovery::write_file(volume, catalog, &target, out)
                },
            );
            println!(
                "{status:?}\t{}\t{}\t{}",
                if item.deleted { "deleted" } else { "in-bin" },
                original.unwrap_or("?"),
                item.note
            );
        }
        println!("tổng: {} mục", items.len());
        Ok(())
    })
}

type Lister = fn(&Volume, &Catalog, &Bitmap) -> Vec<DeletedFile>;

fn files(path: &str, at: Location, list: Lister, output: Option<&Path>) -> Result<()> {
    open(path, at)?.with(|volume, catalog, bitmap| {
        let items = list(volume, catalog, bitmap);
        let mut report = report_in(output)?;
        for item in &items {
            let target = Target {
                status: item.status,
                content_record: item.content_record,
                original_path: Some(&item.path),
                evidence: item.evidence,
            };
            let status = record(
                &mut report,
                item.status,
                item.evidence,
                &item.path,
                item.note,
                (times_of(catalog, item.content_record), item.deleted_at),
                || {
                    let out = output.unwrap_or(Path::new(""));
                    fz_recovery::write_file(volume, catalog, &target, out)
                },
            );
            println!(
                "{status:?}\t{}\t{}\t{}",
                item.size.map_or("?".to_string(), |s| s.to_string()),
                item.path,
                item.note
            );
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
    let source = open_source(path)?;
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
