//! Nghiệm thu G1 với nguồn giả lập lỗi theo danh sách LBA.
#![allow(
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::panic
)]

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use super::*;

const SECTORS: u64 = 8192;

struct Faulty {
    data: Vec<u8>,
    sector: u64,
    bad: Mutex<BTreeSet<u64>>,
    /// Bị rút: mọi lệnh đọc lỗi.
    gone: AtomicBool,
    /// Tự "rút" khi đọc chạm tới LBA này.
    unplug_at: Option<u64>,
    /// (bỏ qua bao nhiêu lệnh, lỗi bao nhiêu lệnh, mã lỗi): mất kết nối rồi tự có lại.
    outage: Mutex<Option<(u32, u32, i32)>>,
}

impl Faulty {
    fn new(sector: u64, bad: &[u64]) -> Self {
        let mut x = 0x2545_F491u32;
        let data = (0..SECTORS * sector)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                (x >> 7) as u8
            })
            .collect();
        Self {
            data,
            sector,
            bad: Mutex::new(bad.iter().copied().collect()),
            gone: AtomicBool::new(false),
            unplug_at: None,
            outage: Mutex::new(None),
        }
    }

    fn id(&self) -> Identity {
        Identity {
            length: self.data.len() as u64,
            sector: self.sector as u32,
            physical_sector: 4096,
            model: "Giả".into(),
            serial: "S1".into(),
        }
    }
}

impl StorageReader for Faulty {
    fn len(&self) -> u64 {
        self.data.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        if let Some((skip, fail, code)) = self.outage.lock().unwrap().as_mut() {
            if *skip > 0 {
                *skip -= 1;
            } else if *fail > 0 {
                *fail -= 1;
                return Err(Error::Io(std::io::Error::from_raw_os_error(*code)));
            }
        }
        let first = offset / self.sector;
        let last = (offset + buf.len() as u64).div_ceil(self.sector);
        if self.unplug_at.is_some_and(|at| first <= at && last > at) {
            self.gone.store(true, Ordering::Relaxed);
        }
        let bad = self.bad.lock().unwrap();
        if self.gone.load(Ordering::Relaxed) || bad.range(first..last).next().is_some() {
            return Err(Error::Io(std::io::Error::from_raw_os_error(5)));
        }
        let from = offset as usize;
        let n = buf.len().min(self.data.len() - from);
        buf[..n].copy_from_slice(&self.data[from..from + n]);
        Ok(n)
    }
}

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("fz-imaging-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn options() -> Options {
    Options {
        block: 256 * 1024,
        ..Options::default()
    }
}

fn run(source: &Faulty, dest: &Path) -> Result<Summary> {
    create(source, &source.id(), dest, &options(), &mut |_, _| true)
}

/// Bản đồ đúng danh sách lỗi; byte tốt khớp; đọc vùng lỗi trả lỗi; nguồn không đổi.
fn verify(source: &Faulty, dest: &Path, bad: &[u64]) {
    let (_, map) = load_map(dest).unwrap();
    let failed: Vec<u64> = map
        .ranges()
        .iter()
        .filter(|r| r.2 == State::Failed)
        .flat_map(|r| r.0..r.0 + r.1)
        .collect();
    assert_eq!(failed, bad);
    assert_eq!(map.count(State::NotRead), 0);
    let image = std::fs::read(dest).unwrap();
    let reader = open(dest).unwrap();
    let size = source.sector as usize;
    let mut buf = vec![0u8; size];
    for lba in 0..SECTORS {
        let at = lba as usize * size;
        let read = reader.read_exact_at(at as u64, &mut buf);
        if bad.contains(&lba) {
            assert!(read.is_err(), "LBA {lba} phải lỗi");
            assert!(image[at..at + size].iter().all(|b| *b == 0));
        } else {
            read.unwrap();
            assert_eq!(buf, source.data[at..at + size]);
        }
    }
    // Đọc vắt qua vùng lỗi cũng phải lỗi, không được trả số 0.
    if let Some(&lba) = bad.iter().find(|l| **l > 0 && !bad.contains(&(*l - 1))) {
        let mut two = vec![0u8; size * 2];
        assert!(reader
            .read_exact_at((lba - 1) * source.sector, &mut two)
            .is_err());
    }
}

#[test]
fn map_matches_the_injected_errors() {
    for sector in [512u64, 4096] {
        // Đầu đĩa, giữa khối 64 KiB, ranh giới khối đọc, cả một khối 64 KiB, cuối đĩa.
        let mut bad = vec![0, 100, 101, 511, 512, SECTORS - 1];
        bad.extend(2048..2048 + 128);
        bad.sort_unstable();
        bad.dedup();
        let source = Faulty::new(sector, &bad);
        let before = hex(&source.data);
        let dir = folder(&format!("errors-{sector}"));
        let dest = dir.join("a.img");
        let summary = run(&source, &dest).unwrap();
        assert_eq!(summary.failed, bad.len() as u64 * sector);
        assert_eq!(summary.good + summary.slow + summary.failed, source.len());
        verify(&source, &dest, &bad);
        assert_eq!(hex(&source.data), before);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn cancelled_run_resumes_to_the_same_image() {
    let bad = [700, 5000];
    let source = Faulty::new(512, &bad);
    let dir = folder("resume");
    let dest = dir.join("a.img");
    let mut calls = 0;
    let first = create(&source, &source.id(), &dest, &options(), &mut |_, _| {
        calls += 1;
        calls <= 3
    })
    .unwrap();
    assert!(first.cancelled && first.not_read > 0 && !first.resumed);
    // Dòng ghi dở ở cuối nhật ký (mất điện) được bỏ qua.
    let mut journal = OpenOptions::new()
        .append(true)
        .open(map_path(&dest))
        .unwrap();
    journal.write_all(b"R\t9\t1\t1\t\xff\xfe").unwrap();
    drop(journal);
    let second = run(&source, &dest).unwrap();
    assert!(second.resumed && !second.cancelled && second.not_read == 0);
    verify(&source, &dest, &bad);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn resume_refuses_another_source_or_a_changed_image() {
    let source = Faulty::new(512, &[]);
    let dir = folder("refuse");
    let dest = dir.join("a.img");
    let mut calls = 0;
    create(&source, &source.id(), &dest, &options(), &mut |_, _| {
        calls += 1;
        calls <= 2
    })
    .unwrap();

    let mut other = source.id();
    other.serial = "S2".into();
    assert!(create(&source, &other, &dest, &options(), &mut |_, _| true).is_err());

    let mut changed = Faulty::new(512, &[]);
    changed.data[0] ^= 1;
    assert!(run(&changed, &dest).is_err());

    let mut image = std::fs::read(&dest).unwrap();
    image[1000] ^= 1;
    std::fs::write(&dest, &image).unwrap();
    assert!(run(&source, &dest).is_err());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn unplugged_source_is_not_recorded_as_bad() {
    let mut source = Faulty::new(512, &[]);
    source.unplug_at = Some(3000);
    let dir = folder("unplug");
    let dest = dir.join("a.img");
    assert!(run(&source, &dest).is_err());
    let (_, map) = load_map(&dest).unwrap();
    assert_eq!(map.count(State::Failed), 0);
    assert!(map.count(State::NotRead) > 0 && map.count(State::Good) > 0);
    // Cắm lại thì đọc nốt.
    let source = Faulty::new(512, &[]);
    assert_eq!(run(&source, &dest).unwrap().not_read, 0);
    verify(&source, &dest, &[]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn skipped_ranges_are_read_by_a_later_run() {
    let source = Faulty::new(512, &[]);
    let dir = folder("skip");
    let dest = dir.join("a.img");
    let skip = Options {
        skip: vec![(1000, 64)],
        ..options()
    };
    let first = create(&source, &source.id(), &dest, &skip, &mut |_, _| true).unwrap();
    assert_eq!((first.skipped, first.not_read), (64 * 512, 0));
    assert!(open(&dest)
        .unwrap()
        .read_exact_at(1000 * 512, &mut [0; 512])
        .is_err());
    assert_eq!(run(&source, &dest).unwrap().skipped, 0);
    verify(&source, &dest, &[]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn existing_files_are_never_overwritten() {
    let source = Faulty::new(512, &[]);
    let dir = folder("keep");
    let dest = dir.join("a.img");
    std::fs::write(&dest, b"du lieu cua nguoi dung").unwrap();
    assert!(run(&source, &dest).is_err());
    assert_eq!(std::fs::read(&dest).unwrap(), b"du lieu cua nguoi dung");
    assert!(!map_path(&dest).exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn map_ranges_merge_and_split() {
    let mut map = SectorMap::new(100);
    map.set(10, 10, State::Good);
    map.set(20, 10, State::Good);
    map.set(15, 2, State::Failed);
    map.set(90, 50, State::Slow);
    assert_eq!(
        map.ranges(),
        [
            (0, 10, State::NotRead),
            (10, 5, State::Good),
            (15, 2, State::Failed),
            (17, 13, State::Good),
            (30, 60, State::NotRead),
            (90, 10, State::Slow),
        ]
    );
    assert_eq!(map.readable_end(10), Some(15));
    assert_eq!(map.readable_end(15), None);
    map.set(0, 100, State::Good);
    assert_eq!(map.ranges(), [(0, 100, State::Good)]);
}

#[test]
fn short_outage_is_not_recorded_as_bad_sectors() {
    // 1167: thiết bị không còn kết nối. 31: lỗi chung, chỉ phát hiện được khi hỏi lại.
    for code in [1167, 31] {
        for skip in [12, 14] {
            let dir = folder(&format!("outage-{code}-{skip}"));
            let dest = dir.join("a.img");
            let source = Faulty::new(512, &[]);
            // `skip` đủ lớn để qua phần lấy mẫu; đợt lỗi ngắn rồi nguồn trở lại.
            *source.outage.lock().unwrap() = Some((skip, 40, code));
            assert!(run(&source, &dest).is_err(), "mã {code}, sau {skip} lệnh");
            let (_, map) = load_map(&dest).unwrap();
            assert_eq!(map.count(State::Failed), 0);
            *source.outage.lock().unwrap() = None;
            let done = run(&source, &dest).unwrap();
            assert_eq!((done.failed, done.not_read), (0, 0));
        }
    }
}
