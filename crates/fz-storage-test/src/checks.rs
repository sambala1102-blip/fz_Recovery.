//! Các bài kiểm tra trên một thiết bị đã mở. Chỉ đọc.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use fz_integrity::Sha256;
use fz_storage::{read_lossy, ImageReader, StorageReader};
use fz_windows::{Device, DriveInfo, Host};

use crate::human;

pub enum Plan {
    Open,
    Sectors(Vec<u64>),
    Random,
    Sequential(u64),
    Full { hash: bool },
    Compare(PathBuf),
}

#[derive(Default)]
pub struct Outcome {
    pub passed: bool,
    pub bytes: u64,
    pub seconds: f64,
    pub errors: u64,
    pub lost: u64,
    pub notes: Vec<String>,
}

impl Outcome {
    pub fn failed(reason: String) -> Self {
        Self {
            notes: vec![reason],
            ..Self::default()
        }
    }

    /// Chỉ giữ vài chục lỗi đầu để báo cáo không phình theo số sector hỏng.
    fn error(&mut self, text: String) {
        self.errors = self.errors.saturating_add(1);
        if self.errors <= 20 {
            self.notes.push(text);
        }
    }
}

const BLOCK: usize = 1 << 20;
const DISCONNECTED: &str = "thiết bị bị tháo hoặc mất kết nối";
const CANCELLED: &str = "người dùng dừng (Ctrl+C)";

/// Đọc qua `read_exact_at` và đếm số byte.
fn read(
    device: &dyn StorageReader,
    offset: u64,
    len: usize,
    outcome: &mut Outcome,
) -> Option<Vec<u8>> {
    let mut buf = vec![0; len];
    match device.read_exact_at(offset, &mut buf) {
        Ok(()) => {
            outcome.bytes = outcome.bytes.saturating_add(len as u64);
            Some(buf)
        }
        Err(e) => {
            outcome.error(format!("lỗi đọc tại offset {offset}, dài {len}: {e}"));
            None
        }
    }
}

fn digest(data: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(data);
    hash.finish_hex()
}

pub fn run(
    plan: &Plan,
    device: &dyn Device,
    drive: &DriveInfo,
    host: &dyn Host,
    out: &mut dyn Write,
) -> io::Result<Outcome> {
    let mut outcome = Outcome::default();
    let started = Instant::now();
    writeln!(out, "Đang đọc dữ liệu...")?;
    let sector = drive.logical_sector as usize;
    let passed = match plan {
        Plan::Open => {
            let first = read(device, 0, sector, &mut outcome);
            outcome.notes.push(
                "Handle chỉ xin GENERIC_READ; chương trình không có đường ghi vào thiết bị.".into(),
            );
            first.is_some()
        }
        Plan::Sectors(list) => sectors(device, list, sector, &mut outcome, out)?,
        Plan::Random => random(device, sector as u64, host, &mut outcome),
        Plan::Sequential(limit) => scan(
            device,
            (*limit).min(device.len()),
            false,
            host,
            &mut outcome,
            out,
        )?,
        Plan::Full { hash } => scan(device, device.len(), *hash, host, &mut outcome, out)?,
        Plan::Compare(path) => compare(device, path, host, &mut outcome, out)?,
    };
    outcome.seconds = started.elapsed().as_secs_f64();
    if !device.still_present() {
        outcome.notes.push(DISCONNECTED.into());
        outcome.passed = false;
    } else {
        outcome.passed = passed && outcome.errors == 0;
    }
    Ok(outcome)
}

fn sectors(
    device: &dyn Device,
    list: &[u64],
    sector: usize,
    outcome: &mut Outcome,
    out: &mut dyn Write,
) -> io::Result<bool> {
    let mut passed = true;
    for &lba in list {
        let data = lba
            .checked_mul(sector as u64)
            .and_then(|at| Some((at, read(device, at, sector, outcome)?)));
        match data {
            Some((at, data)) => {
                let hex: String = data.iter().take(16).map(|b| format!("{b:02x} ")).collect();
                let note = format!("LBA {lba} (offset {at}): {hex}… SHA-256 {}", digest(&data));
                writeln!(out, "  {note}")?;
                outcome.notes.push(note);
            }
            None => {
                passed = false;
                outcome.notes.push(format!("LBA {lba}: không đọc được"));
            }
        }
    }
    Ok(passed)
}

/// Phép thử ngẫu nhiên tái lập được từ seed ghi trong báo cáo (xorshift64).
fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

const RANDOM_READS: u32 = 2000;

/// Mỗi lần: đọc một đoạn lệch sector, rồi đọc đoạn căn chỉnh bao trùm nó; phần
/// chung phải giống hệt. Sau đó thử các ranh giới phải bị từ chối.
fn random(device: &dyn Device, sector: u64, host: &dyn Host, outcome: &mut Outcome) -> bool {
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1, |d| d.as_nanos() as u64)
        | 1;
    let mut state = seed;
    outcome.notes.push(format!("Seed: {seed}"));
    let size = device.len();
    let mut mismatches = 0u32;
    let mut done = 0u32;
    while done < RANDOM_READS {
        if host.cancelled() {
            outcome.notes.push(CANCELLED.into());
            return false;
        }
        let len = next(&mut state)
            .checked_rem(sector.saturating_mul(3))
            .unwrap_or(0)
            .saturating_add(1)
            .min(size);
        let offset = next(&mut state)
            .checked_rem(size.saturating_sub(len).saturating_add(1))
            .unwrap_or(0);
        let start = offset.saturating_sub(offset.checked_rem(sector).unwrap_or(0));
        let end = offset
            .saturating_add(len)
            .checked_next_multiple_of(sector)
            .unwrap_or(size)
            .min(size);
        let odd = read(device, offset, len as usize, outcome);
        let even = read(device, start, end.saturating_sub(start) as usize, outcome);
        match (odd, even) {
            (Some(odd), Some(even)) => {
                let from = offset.saturating_sub(start) as usize;
                if even.get(from..from.saturating_add(odd.len())) != Some(odd.as_slice()) {
                    mismatches = mismatches.saturating_add(1);
                }
            }
            _ => {
                if !device.still_present() {
                    return false;
                }
            }
        }
        done = done.saturating_add(1);
    }
    outcome.notes.push(format!(
        "{done} cặp đọc ngẫu nhiên, {mismatches} cặp lệch nhau"
    ));

    let tail = read(device, size.saturating_sub(1), 1, outcome).is_some();
    let beyond = [
        (size.saturating_sub(1), 2),
        (size, 1),
        (u64::MAX, 2),
        (u64::MAX.saturating_sub(sector), sector as usize),
    ]
    .into_iter()
    .all(|(at, len)| device.read_exact_at(at, &mut vec![0; len]).is_err());
    outcome.notes.push(format!(
        "Đọc byte cuối: {}; yêu cầu vượt giới hạn: {}",
        if tail { "được" } else { "LỖI" },
        if beyond {
            "đều bị từ chối"
        } else {
            "KHÔNG bị từ chối"
        }
    ));
    mismatches == 0 && tail && beyond
}

fn progress(out: &mut dyn Write, done: u64, total: u64, started: Instant) -> io::Result<()> {
    let seconds = started.elapsed().as_secs_f64();
    let speed = if seconds > 0.0 {
        done as f64 / seconds / 1e6
    } else {
        0.0
    };
    let percent = if total == 0 {
        100.0
    } else {
        done as f64 * 100.0 / total as f64
    };
    write!(
        out,
        "\r  {percent:5.1}%  {} / {}  {speed:7.1} MB/s  {seconds:6.0} s   ",
        human(done),
        human(total)
    )?;
    out.flush()
}

/// Đọc tuần tự `[0, total)`. Vùng lỗi được thu nhỏ tới sector, đếm rồi đọc tiếp.
fn scan(
    device: &dyn Device,
    total: u64,
    hashing: bool,
    host: &dyn Host,
    outcome: &mut Outcome,
    out: &mut dyn Write,
) -> io::Result<bool> {
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; BLOCK];
    let started = Instant::now();
    let mut shown = Instant::now();
    let mut done = 0u64;
    let mut stopped = None;
    while done < total {
        if host.cancelled() {
            stopped = Some(CANCELLED);
            break;
        }
        let len = usize::try_from(total.saturating_sub(done))
            .unwrap_or(BLOCK)
            .min(BLOCK);
        let Some(part) = buf.get_mut(..len) else {
            break;
        };
        let mut lost = 0;
        if let Err(e) = device.read_exact_at(done, part) {
            // Phải hỏi trước khi thử lại từng sector: thiết bị đã rút thì dừng ngay.
            if !device.still_present() {
                outcome.error(format!("tại offset {done}: {e}"));
                stopped = Some(DISCONNECTED);
                break;
            }
            outcome.error(format!("lỗi đọc trong khối tại offset {done}: {e}"));
            lost = read_lossy(device, done, part);
            outcome.lost = outcome.lost.saturating_add(lost);
        }
        if hashing {
            hash.update(part);
        }
        done = done.saturating_add(len as u64);
        outcome.bytes = outcome
            .bytes
            .saturating_add((len as u64).saturating_sub(lost));
        if shown.elapsed().as_millis() >= 500 || done >= total {
            shown = Instant::now();
            progress(out, done, total, started)?;
        }
    }
    writeln!(out)?;
    if let Some(reason) = stopped {
        outcome
            .notes
            .push(format!("Dừng ở offset {done}/{total}: {reason}"));
        return Ok(false);
    }
    outcome.notes.push(format!("Đã đọc hết {total} byte"));
    if hashing {
        if outcome.errors == 0 {
            outcome
                .notes
                .push(format!("SHA-256: {}", hash.finish_hex()));
        } else {
            outcome.notes.push(
                "Không đưa SHA-256: có vùng không đọc được nên mã băm không đúng nguồn".into(),
            );
        }
    }
    Ok(outcome.errors == 0)
}

/// Phần dữ liệu đĩa bên trong image: VHD cố định có thêm 512 byte chân trang.
fn payload(image: &ImageReader) -> Result<u64, String> {
    let len = image.len();
    let Some(at) = len.checked_sub(512) else {
        return Ok(len);
    };
    let mut footer = [0u8; 512];
    image
        .read_exact_at(at, &mut footer)
        .map_err(|e| e.to_string())?;
    if footer.get(..8) != Some(b"conectix".as_slice()) {
        return Ok(len);
    }
    // Trường Disk Type (big-endian) tại 60: 2 là VHD cố định.
    if footer.get(60..64) != Some([0, 0, 0, 2].as_slice()) {
        return Err("chỉ so được VHD cố định, không so được VHD động".into());
    }
    Ok(at)
}

fn compare(
    device: &dyn Device,
    path: &Path,
    host: &dyn Host,
    outcome: &mut Outcome,
    out: &mut dyn Write,
) -> io::Result<bool> {
    let image = ImageReader::open(path)
        .map_err(|e| e.to_string())
        .and_then(|image| Ok((payload(&image)?, image)));
    let (total, image) = match image {
        Ok(v) => v,
        Err(e) => {
            outcome.notes.push(format!("Không mở được image: {e}"));
            return Ok(false);
        }
    };
    outcome.notes.push(format!(
        "Image: {} ({total} byte dữ liệu); thiết bị: {} byte",
        path.display(),
        device.len()
    ));
    if total == 0 || total > device.len() {
        outcome
            .notes
            .push("Image rỗng hoặc lớn hơn thiết bị".into());
        return Ok(false);
    }
    if total < device.len() {
        outcome
            .notes
            .push("Chỉ so phần đầu thiết bị, đúng bằng độ dài image".into());
    }
    let (mut a, mut b) = (Sha256::new(), Sha256::new());
    let (mut left, mut right) = (vec![0u8; BLOCK], vec![0u8; BLOCK]);
    let started = Instant::now();
    let mut done = 0u64;
    let mut first_difference = None;
    while done < total {
        if host.cancelled() {
            outcome.notes.push(CANCELLED.into());
            return Ok(false);
        }
        let len = usize::try_from(total.saturating_sub(done))
            .unwrap_or(BLOCK)
            .min(BLOCK);
        let (Some(x), Some(y)) = (left.get_mut(..len), right.get_mut(..len)) else {
            break;
        };
        if let Err(e) = image.read_exact_at(done, x) {
            outcome.error(format!("lỗi đọc image tại {done}: {e}"));
            return Ok(false);
        }
        if let Err(e) = device.read_exact_at(done, y) {
            outcome.error(format!("lỗi đọc thiết bị tại {done}: {e}"));
            return Ok(false);
        }
        if first_difference.is_none() {
            first_difference = x
                .iter()
                .zip(y.iter())
                .position(|(p, q)| p != q)
                .map(|i| done.saturating_add(i as u64));
        }
        a.update(x);
        b.update(y);
        done = done.saturating_add(len as u64);
        outcome.bytes = outcome.bytes.saturating_add(len as u64);
        progress(out, done, total, started)?;
    }
    writeln!(out)?;
    let (a, b) = (a.finish_hex(), b.finish_hex());
    outcome
        .notes
        .push(format!("SHA-256 qua ImageReader:         {a}"));
    outcome
        .notes
        .push(format!("SHA-256 qua PhysicalDriveReader: {b}"));
    if let Some(at) = first_difference {
        outcome
            .notes
            .push(format!("Byte khác nhau đầu tiên tại offset {at}"));
    }
    Ok(a == b && first_difference.is_none())
}
