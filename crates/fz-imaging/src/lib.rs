//! Tạo ảnh đĩa raw kèm bản đồ sector. Nguồn chỉ được đọc qua `StorageReader`.
//!
//! `<ảnh>` là bản sao byte của nguồn; vùng không đọc được để trống (số 0).
//! `<ảnh>.fzmap` là nhật ký chỉ ghi nối thêm: định danh nguồn, rồi mỗi lần đọc một
//! dòng có CRC. Dữ liệu được đẩy xuống đĩa TRƯỚC dòng nhật ký mô tả nó, nên mất điện
//! chỉ làm mất phần chưa ghi nhật ký (đọc lại được).
//!
//! Chỉ có một lượt đọc: khối lớn, khối lỗi thì chia nhỏ để khoanh đúng sector hỏng.
//! Đọc lại sector hỏng, đọc ngược, nhiều lượt: chưa có. Không có hạn chờ cho một
//! lệnh đọc bị treo.

mod map;
pub use map::{SectorMap, State};

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use fz_core::{Error, Result};
use fz_integrity::{crc32, Sha256};
use fz_storage::{ImageReader, StorageReader};

/// Đọc lại được cả khối này mới kết luận là nguồn còn đó.
const PROBE: usize = 4096;
/// Khối trung gian khi chia nhỏ khối lỗi.
const MIDDLE: u64 = 64 * 1024;
/// Đẩy dữ liệu và nhật ký xuống đĩa sau mỗi chừng này byte.
const FLUSH_EVERY: u64 = 64 << 20;

/// Nguồn đã tạo ảnh là nguồn nào. Dùng để từ chối chạy tiếp trên đĩa khác.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Identity {
    pub length: u64,
    pub sector: u32,
    pub physical_sector: u32,
    pub model: String,
    pub serial: String,
}

#[derive(Debug, Clone)]
pub struct Options {
    /// Kích thước một lệnh đọc, byte (làm tròn theo sector).
    pub block: u64,
    /// Đọc thành công nhưng lâu hơn ngưỡng này thì đánh dấu `Slow`.
    pub slow_ms: u128,
    /// Khoảng (LBA đầu, số sector) cố ý không đọc ở lượt này.
    pub skip: Vec<(u64, u64)>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            block: 1 << 20,
            slow_ms: 1000,
            skip: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    /// Số byte theo từng trạng thái.
    pub good: u64,
    pub slow: u64,
    pub failed: u64,
    pub skipped: u64,
    pub not_read: u64,
    /// Người dùng dừng giữa chừng; chạy lại cùng đường dẫn để tiếp tục.
    pub cancelled: bool,
    /// Tiếp tục từ lần chạy trước.
    pub resumed: bool,
}

/// Đường dẫn file bản đồ của một ảnh.
pub fn map_path(image: &Path) -> PathBuf {
    let mut name = image.as_os_str().to_owned();
    name.push(".fzmap");
    PathBuf::from(name)
}

fn hex(data: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(data);
    hash.finish_hex()
}

/// Vài sector rải khắp nguồn: đầu (bảng phân vùng), cuối, và tám điểm ở giữa.
fn sample_points(id: &Identity) -> Vec<u64> {
    let count = id.length.checked_div(u64::from(id.sector)).unwrap_or(0);
    let mut points = vec![0, 1, 2, count.saturating_sub(1)];
    let step = count.checked_div(9).unwrap_or(0);
    points.extend((1..9u64).map(|i| i.saturating_mul(step)));
    points.retain(|p| *p < count);
    points.sort_unstable();
    points.dedup();
    points
}

/// Băm của sector mẫu; `None` nếu không đọc được.
fn sample(source: &dyn StorageReader, lba: u64, sector: u32) -> Option<String> {
    let mut buf = vec![0u8; sector as usize];
    let at = lba.checked_mul(u64::from(sector))?;
    source.read_exact_at(at, &mut buf).ok()?;
    Some(hex(&buf))
}

fn clean(text: &str) -> String {
    text.replace(['\t', '\r', '\n', '|'], " ")
}

fn header(id: &Identity, samples: &[(u64, Option<String>)]) -> String {
    let list: Vec<String> = samples
        .iter()
        .map(|(lba, h)| format!("{lba}:{}", h.as_deref().unwrap_or("-")))
        .collect();
    format!(
        "FZMAP1\t{}\t{}\t{}\t{}\t{}\t{}",
        id.length,
        id.sector,
        id.physical_sector,
        clean(&id.model),
        clean(&id.serial),
        list.join(",")
    )
}

fn sealed(body: &str) -> String {
    format!("{body}|{:08x}\n", crc32(body.as_bytes()))
}

fn unseal(line: &str) -> Option<&str> {
    let (body, sum) = line.strip_suffix('\n')?.rsplit_once('|')?;
    (u32::from_str_radix(sum, 16).ok()? == crc32(body.as_bytes())).then_some(body)
}

/// Một lần đọc, như đã ghi trong nhật ký.
struct Record {
    lba: u64,
    count: u64,
    /// `None`: lần đọc khối lớn bị lỗi, chỉ ghi lại, không đổi bản đồ.
    state: Option<State>,
    hash: String,
}

fn parse_record(body: &str) -> Option<Record> {
    let mut f = body.split('\t');
    if f.next()? != "R" {
        return None;
    }
    let lba = f.next()?.parse().ok()?;
    let count = f.next()?.parse().ok()?;
    // lượt, lần thử, thời điểm, thời gian đọc
    for _ in 0..4 {
        f.next()?;
    }
    let state = State::from_code(f.next()?);
    // mã lỗi, số byte trả về
    f.next()?;
    f.next()?;
    let hash = f.next()?.to_string();
    Some(Record {
        lba,
        count,
        state,
        hash,
    })
}

struct Loaded {
    id: Identity,
    samples: Vec<(u64, Option<String>)>,
    records: Vec<Record>,
    /// Số byte nhật ký nguyên vẹn; phần sau là dòng ghi dở.
    valid: u64,
}

fn load(path: &Path) -> Result<Loaded> {
    let mut reader = BufReader::new(File::open(path)?);
    let mut line = String::new();
    let bad = Error::Invalid("file .fzmap hỏng hoặc không phải bản đồ của FZ");
    reader.read_line(&mut line)?;
    let head = unseal(&line).ok_or(bad)?;
    let mut f = head.split('\t');
    let mut next = || f.next().ok_or(Error::Invalid("phần đầu file .fzmap"));
    if next()? != "FZMAP1" {
        return Err(Error::Invalid("không phải bản đồ của FZ"));
    }
    let number = |t: &str| {
        t.parse::<u64>()
            .map_err(|_| Error::Invalid("phần đầu file .fzmap"))
    };
    let length = number(next()?)?;
    let sector = u32::try_from(number(next()?)?).unwrap_or(0);
    let physical_sector = u32::try_from(number(next()?)?).unwrap_or(0);
    let model = next()?.to_string();
    let serial = next()?.to_string();
    let samples = next()?
        .split(',')
        .filter_map(|s| s.split_once(':'))
        .map(|(lba, h)| Ok((number(lba)?, (h != "-").then(|| h.to_string()))))
        .collect::<Result<Vec<_>>>()?;
    if !(512..=65536).contains(&sector) || length == 0 {
        return Err(Error::Invalid("phần đầu file .fzmap"));
    }
    let mut valid = line.len() as u64;
    let mut records = Vec::new();
    loop {
        line.clear();
        // Byte rác (ghi dở khi mất điện) có thể không phải UTF-8.
        let mut raw = Vec::new();
        let n = reader.read_until(b'\n', &mut raw)?;
        if n == 0 {
            break;
        }
        let parsed = std::str::from_utf8(&raw)
            .ok()
            .and_then(unseal)
            .and_then(parse_record);
        match parsed {
            Some(r) => records.push(r),
            // Chỉ dòng cuối được phép hỏng.
            None if reader.fill_buf()?.is_empty() => break,
            None => return Err(Error::Invalid("file .fzmap hỏng ở giữa")),
        }
        valid = valid.saturating_add(n as u64);
    }
    Ok(Loaded {
        id: Identity {
            length,
            sector,
            physical_sector,
            model,
            serial,
        },
        samples,
        records,
        valid,
    })
}

impl Loaded {
    fn map(&self) -> Result<SectorMap> {
        let sectors = self
            .id
            .length
            .checked_div(u64::from(self.id.sector))
            .unwrap_or(0);
        let mut map = SectorMap::new(sectors);
        for r in &self.records {
            if let Some(state) = r.state {
                if r.lba.checked_add(r.count).is_none_or(|end| end > sectors) {
                    return Err(Error::Invalid("bản ghi trong .fzmap vượt kích thước nguồn"));
                }
                map.set(r.lba, r.count, state);
            }
        }
        Ok(map)
    }
}

/// Định danh và bản đồ của một ảnh đã tạo.
pub fn load_map(image: &Path) -> Result<(Identity, SectorMap)> {
    let loaded = load(&map_path(image))?;
    let map = loaded.map()?;
    Ok((loaded.id, map))
}

struct Writer {
    image: File,
    journal: File,
    pending: String,
    unflushed: u64,
    sector: u64,
}

impl Writer {
    #[allow(clippy::too_many_arguments)]
    fn record(
        &mut self,
        lba: u64,
        count: u64,
        duration_ms: u128,
        state: &str,
        error: i32,
        returned: u64,
        hash: &str,
    ) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        // Lượt 1, lần thử 1: chưa có lượt đọc lại.
        self.pending.push_str(&sealed(&format!(
            "R\t{lba}\t{count}\t1\t1\t{now}\t{duration_ms}\t{state}\t{error}\t{returned}\t{hash}"
        )));
    }

    fn put(&mut self, lba: u64, data: &[u8]) -> Result<()> {
        self.image
            .seek(SeekFrom::Start(lba.saturating_mul(self.sector)))?;
        self.image.write_all(data)?;
        self.unflushed = self.unflushed.saturating_add(data.len() as u64);
        Ok(())
    }

    /// Dữ liệu trước, nhật ký sau.
    fn flush(&mut self) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        self.image.sync_data()?;
        self.journal.write_all(self.pending.as_bytes())?;
        self.journal.sync_data()?;
        self.pending.clear();
        self.unflushed = 0;
        Ok(())
    }
}

fn os_code(error: &Error) -> i32 {
    match error {
        Error::Io(e) => e.raw_os_error().unwrap_or(-1),
        _ => -1,
    }
}

/// Tạo ảnh của `source` tại `dest`, hoặc tiếp tục nếu ảnh và bản đồ đã có và đúng
/// nguồn. Không bao giờ ghi đè file không phải của lần tạo ảnh này.
///
/// `progress(đã xử lý, tổng)` trả `false` để dừng. Nơi gọi phải tự bảo đảm `dest`
/// không nằm trên nguồn.
pub fn create(
    source: &dyn StorageReader,
    id: &Identity,
    dest: &Path,
    options: &Options,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<Summary> {
    let sector = u64::from(id.sector);
    if !(512..=65536).contains(&id.sector) || id.length != source.len() || id.length == 0 {
        return Err(Error::Invalid("định danh nguồn không khớp nguồn"));
    }
    if id.length.checked_rem(sector) != Some(0) {
        return Err(Error::Invalid("kích thước nguồn không chia hết cho sector"));
    }
    let sectors = id.length.checked_div(sector).unwrap_or(0);
    let map_file = map_path(dest);
    let resumed = match (dest.symlink_metadata(), map_file.symlink_metadata()) {
        (Err(_), Err(_)) => false,
        (Ok(a), Ok(b)) if a.is_file() && b.is_file() => true,
        _ => return Err(Error::Invalid(
            "đã có file ảnh hoặc file .fzmap không đi thành cặp: không ghi đè, hãy chọn tên khác",
        )),
    };
    let (mut map, image, journal) = if resumed {
        resume(source, id, dest, &map_file)?
    } else {
        start(source, id, dest, &map_file)?
    };
    let mut writer = Writer {
        image,
        journal,
        pending: String::new(),
        unflushed: 0,
        sector,
    };

    let block = options.block.clamp(sector, 16 << 20);
    let per_read = block.checked_div(sector).unwrap_or(1).max(1);
    let per_middle = MIDDLE.checked_div(sector).unwrap_or(1).max(1);
    let mut buf = vec![0u8; per_read.saturating_mul(sector) as usize];
    let mut summary = Summary {
        resumed,
        ..Summary::default()
    };
    // Vùng `Skipped` của lần trước trở lại chưa đọc; chỉ bỏ những gì lần này yêu cầu.
    for (lba, count, state) in map.ranges() {
        if state == State::Skipped {
            map.set(lba, count, State::NotRead);
        }
    }
    for &(lba, count) in &options.skip {
        for (at, len) in map.unread(lba, count.min(sectors.saturating_sub(lba))) {
            map.set(at, len, State::Skipped);
            writer.record(at, len, 0, State::Skipped.code(), 0, 0, "-");
        }
    }
    let todo: Vec<(u64, u64)> = map
        .ranges()
        .into_iter()
        .filter(|r| r.2 == State::NotRead)
        .map(|r| (r.0, r.1))
        .collect();
    'ranges: for (first, length) in todo {
        let end = first.saturating_add(length);
        let mut lba = first;
        while lba < end {
            let done = sectors
                .saturating_sub(map.count(State::NotRead))
                .saturating_mul(sector);
            if !progress(done, id.length) {
                summary.cancelled = true;
                break 'ranges;
            }
            let count = per_read.min(end.saturating_sub(lba));
            let part = buf
                .get_mut(..count.saturating_mul(sector) as usize)
                .ok_or(Error::Invalid("vị trí buffer"))?;
            let started = Instant::now();
            match source.read_exact_at(lba.saturating_mul(sector), part) {
                Ok(()) => {
                    good(&mut writer, &mut map, lba, part, started, options.slow_ms)?;
                }
                Err(e) => {
                    let ms = started.elapsed().as_millis();
                    writer.record(lba, count, ms, "X", os_code(&e), 0, "-");
                    let mark = writer.pending.len();
                    let failed = if device_gone(os_code(&e)) {
                        None
                    } else {
                        split(
                            source,
                            &mut writer,
                            &mut map,
                            (lba, count, per_middle),
                            part,
                            options.slow_ms,
                        )?
                    };
                    // Nguồn mất kết nối thì bỏ cả khối, không ghi thành sector hỏng.
                    if failed.is_none() {
                        writer.pending.truncate(mark);
                        map.set(lba, count, State::NotRead);
                        writer.flush()?;
                        return Err(Error::Invalid(
                            "không còn đọc được nguồn (bị rút hoặc mất kết nối); đã lưu tiến độ",
                        ));
                    }
                    writer.flush()?;
                }
            }
            if writer.unflushed >= FLUSH_EVERY {
                writer.flush()?;
            }
            lba = lba.saturating_add(count);
        }
    }
    writer.flush()?;
    let bytes = |state| map.count(state).saturating_mul(sector);
    summary.good = bytes(State::Good);
    summary.slow = bytes(State::Slow);
    summary.failed = bytes(State::Failed);
    summary.skipped = bytes(State::Skipped);
    summary.not_read = bytes(State::NotRead);
    Ok(summary)
}

fn good(
    writer: &mut Writer,
    map: &mut SectorMap,
    lba: u64,
    data: &[u8],
    started: Instant,
    slow_ms: u128,
) -> Result<()> {
    let ms = started.elapsed().as_millis();
    let state = if ms > slow_ms {
        State::Slow
    } else {
        State::Good
    };
    let count = (data.len() as u64).checked_div(writer.sector).unwrap_or(0);
    writer.put(lba, data)?;
    writer.record(
        lba,
        count,
        ms,
        state.code(),
        0,
        data.len() as u64,
        &hex(data),
    );
    map.set(lba, count, state);
    Ok(())
}

/// Đọc lại một khối lỗi theo khối 64 KiB rồi từng sector, mỗi chỗ một lần. Trả về số
/// sector không đọc được.
fn split(
    source: &dyn StorageReader,
    writer: &mut Writer,
    map: &mut SectorMap,
    (first, count, per_middle): (u64, u64, u64),
    buf: &mut [u8],
    slow_ms: u128,
) -> Result<Option<u64>> {
    let sector = writer.sector;
    let mut failed = 0u64;
    let end = first.saturating_add(count);
    let mut lba = first;
    while lba < end {
        let n = per_middle.min(end.saturating_sub(lba));
        let part = buf
            .get_mut(..n.saturating_mul(sector) as usize)
            .ok_or(Error::Invalid("vị trí buffer"))?;
        let started = Instant::now();
        let result = source.read_exact_at(lba.saturating_mul(sector), part);
        if result.is_ok() {
            good(writer, map, lba, part, started, slow_ms)?;
        } else if result.is_err_and(|e| device_gone(os_code(&e))) {
            return Ok(None);
        } else {
            for (i, one) in part.chunks_mut(sector as usize).enumerate() {
                let at = lba.saturating_add(i as u64);
                let started = Instant::now();
                match source.read_exact_at(at.saturating_mul(sector), one) {
                    Ok(()) => good(writer, map, at, one, started, slow_ms)?,
                    Err(e) => {
                        // Hỏi lại ngay: nguồn mất giữa chừng rồi trở lại trước
                        // khi xong khối thì kiểm một lần ở cuối sẽ không thấy.
                        if device_gone(os_code(&e)) || !alive(source, map, sector, first) {
                            return Ok(None);
                        }
                        let ms = started.elapsed().as_millis();
                        let code = State::Failed.code();
                        writer.record(at, 1, ms, code, os_code(&e), 0, "-");
                        map.set(at, 1, State::Failed);
                        failed = failed.saturating_add(1);
                    }
                }
            }
        }
        lba = lba.saturating_add(n);
    }
    Ok(Some(failed))
}

/// Mã lỗi Windows nghĩa là thiết bị không còn đó, không phải sector hỏng:
/// ERROR_NOT_READY, ERROR_DEV_NOT_EXIST, ERROR_NO_SUCH_DEVICE,
/// ERROR_DEVICE_NOT_CONNECTED.
fn device_gone(code: i32) -> bool {
    matches!(code, 21 | 55 | 433 | 1167)
}

/// Còn đọc được một chỗ nào đó ngoài khối vừa lỗi không.
fn alive(source: &dyn StorageReader, map: &SectorMap, sector: u64, bad: u64) -> bool {
    let sectors = source.len().checked_div(sector).unwrap_or(0);
    let mut places: Vec<u64> = map.first_readable().into_iter().collect();
    places.extend([0, sectors / 2, sectors.saturating_sub(16)]);
    let mut buf = vec![0u8; PROBE.max(sector as usize)];
    places.into_iter().filter(|p| *p != bad).any(|lba| {
        let at = lba.saturating_mul(sector);
        let len = (buf.len() as u64).min(source.len().saturating_sub(at)) as usize;
        buf.get_mut(..len)
            .is_some_and(|b| !b.is_empty() && source.read_exact_at(at, b).is_ok())
    })
}

fn start(
    source: &dyn StorageReader,
    id: &Identity,
    dest: &Path,
    map_file: &Path,
) -> Result<(SectorMap, File, File)> {
    let image = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(dest)?;
    // Giữ chỗ ngay: thiếu dung lượng thì biết từ đầu chứ không phải giữa chừng.
    if let Err(e) = image.set_len(id.length) {
        drop(image);
        std::fs::remove_file(dest)?;
        return Err(Error::Io(e));
    }
    let mut journal = OpenOptions::new()
        .append(true)
        .create_new(true)
        .open(map_file)?;
    let samples: Vec<(u64, Option<String>)> = sample_points(id)
        .into_iter()
        .map(|lba| (lba, sample(source, lba, id.sector)))
        .collect();
    journal.write_all(sealed(&header(id, &samples)).as_bytes())?;
    journal.sync_data()?;
    let sectors = id.length.checked_div(u64::from(id.sector)).unwrap_or(0);
    Ok((SectorMap::new(sectors), image, journal))
}

/// Chỉ tiếp tục khi chắc là cùng nguồn và ảnh chưa bị đổi.
fn resume(
    source: &dyn StorageReader,
    id: &Identity,
    dest: &Path,
    map_file: &Path,
) -> Result<(SectorMap, File, File)> {
    let loaded = load(map_file)?;
    let mut expected = id.clone();
    expected.model = clean(&expected.model);
    expected.serial = clean(&expected.serial);
    if loaded.id != expected {
        return Err(Error::Invalid(
            "bản đồ thuộc về nguồn khác (model, serial, dung lượng hoặc sector không khớp)",
        ));
    }
    let mut compared = 0u32;
    for (lba, old) in &loaded.samples {
        if let (Some(old), Some(new)) = (old, sample(source, *lba, id.sector)) {
            if *old != new {
                return Err(Error::Invalid(
                    "nội dung nguồn đã đổi so với lúc bắt đầu tạo ảnh: từ chối tiếp tục",
                ));
            }
            compared = compared.saturating_add(1);
        }
    }
    if compared == 0 {
        return Err(Error::Invalid(
            "không đọc được sector mẫu nào để xác nhận đúng nguồn",
        ));
    }
    let mut image = OpenOptions::new().read(true).write(true).open(dest)?;
    if image.metadata()?.len() != id.length {
        return Err(Error::Invalid("file ảnh sai kích thước"));
    }
    let map = loaded.map()?;
    let sector = u64::from(id.sector);
    for r in &loaded.records {
        if !matches!(r.state, Some(State::Good | State::Slow)) {
            continue;
        }
        let len = r.count.saturating_mul(sector);
        if len > 16 << 20 {
            return Err(Error::Invalid("bản ghi trong .fzmap quá lớn"));
        }
        let mut block = vec![0u8; len as usize];
        image.seek(SeekFrom::Start(r.lba.saturating_mul(sector)))?;
        image.read_exact(&mut block)?;
        if hex(&block) != r.hash {
            return Err(Error::Invalid(
                "dữ liệu trong ảnh không khớp checksum của bản đồ: từ chối tiếp tục",
            ));
        }
    }
    let journal = OpenOptions::new().write(true).open(map_file)?;
    // Bỏ dòng ghi dở trước khi ghi nối.
    journal.set_len(loaded.valid)?;
    drop(journal);
    let journal = OpenOptions::new().append(true).open(map_file)?;
    Ok((map, image, journal))
}

/// Ảnh có bản đồ: vùng chưa đọc được trên đĩa gốc trả lỗi đọc, không trả số 0 thay thế.
pub struct MappedImage {
    image: ImageReader,
    map: SectorMap,
    sector: u64,
}

impl StorageReader for MappedImage {
    fn len(&self) -> u64 {
        self.image.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        if offset >= self.len() || buf.is_empty() {
            return Ok(0);
        }
        let lba = offset.checked_div(self.sector).unwrap_or(0);
        let Some(end) = self.map.readable_end(lba) else {
            return Err(Error::Io(std::io::Error::other(
                "vùng này chưa đọc được trên đĩa gốc (theo .fzmap)",
            )));
        };
        let available = end.saturating_mul(self.sector).saturating_sub(offset);
        let n = available.min(buf.len() as u64) as usize;
        let part = buf.get_mut(..n).ok_or(Error::Invalid("vị trí buffer"))?;
        self.image.read_at(offset, part)
    }
}

/// Nguồn là file: ảnh thường, hoặc ảnh có `.fzmap` đi cùng.
pub enum Source {
    Plain(ImageReader),
    Mapped(Box<MappedImage>),
}

impl StorageReader for Source {
    fn len(&self) -> u64 {
        match self {
            Self::Plain(r) => r.len(),
            Self::Mapped(r) => r.len(),
        }
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        match self {
            Self::Plain(r) => r.read_at(offset, buf),
            Self::Mapped(r) => r.read_at(offset, buf),
        }
    }
}

/// Mở file nguồn chỉ đọc. Có bản đồ mà bản đồ hỏng hoặc lệch thì từ chối.
pub fn open(path: impl AsRef<Path>) -> Result<Source> {
    // Đi theo link trước, để tìm `.fzmap` cạnh file thật.
    let real = std::fs::canonicalize(path.as_ref())?;
    let direct = map_path(path.as_ref()).symlink_metadata().is_ok();
    let path = if direct {
        path.as_ref()
    } else {
        real.as_path()
    };
    let image = ImageReader::open(path)?;
    if map_path(path).symlink_metadata().is_err() {
        return Ok(Source::Plain(image));
    }
    let (id, map) = load_map(path)?;
    if id.length != image.len() {
        return Err(Error::Invalid("file ảnh và .fzmap không khớp kích thước"));
    }
    Ok(Source::Mapped(Box::new(MappedImage {
        image,
        map,
        sector: u64::from(id.sector),
    })))
}

#[cfg(test)]
mod tests;
