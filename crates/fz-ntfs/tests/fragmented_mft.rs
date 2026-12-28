//! $MFT phân mảnh: phần run thứ hai nằm trong extension record của record 0.
#![allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use fz_core::{Error, Result};
use fz_ntfs::volume::Volume;
use fz_storage::StorageReader;

struct Memory(Vec<u8>);

impl StorageReader for Memory {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let from = usize::try_from(offset).map_err(|_| Error::Invalid("offset"))?;
        let data = self.0.get(from..).unwrap_or_default();
        let n = data.len().min(buf.len());
        buf[..n].copy_from_slice(&data[..n]);
        Ok(n)
    }
}

fn attribute(first_vcn: u64, data_size: u64, mapping: &[u8]) -> Vec<u8> {
    let mut a = vec![0u8; 64];
    a.extend_from_slice(mapping);
    a.resize(a.len().next_multiple_of(8), 0);
    let len = a.len() as u32;
    a[0..4].copy_from_slice(&0x80u32.to_le_bytes());
    a[4..8].copy_from_slice(&len.to_le_bytes());
    a[8] = 1;
    a[0x10..0x18].copy_from_slice(&first_vcn.to_le_bytes());
    a[0x20] = 64;
    a[0x30..0x38].copy_from_slice(&data_size.to_le_bytes());
    a[0x38..0x40].copy_from_slice(&data_size.to_le_bytes());
    a
}

fn record(base: u64, attr: &[u8]) -> Vec<u8> {
    let mut r = vec![0u8; 1024];
    r[..4].copy_from_slice(b"FILE");
    r[4] = 48;
    r[6] = 3;
    r[0x10] = 1;
    r[0x14] = 56;
    r[0x16] = 1;
    r[0x20..0x28].copy_from_slice(&base.to_le_bytes());
    r[56..56 + attr.len()].copy_from_slice(attr);
    let end = 56 + attr.len();
    r[end..end + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    r[0x18..0x1C].copy_from_slice(&((end + 8) as u32).to_le_bytes());
    r
}

#[test]
fn follows_mft_extension_record() {
    let mut disk = vec![0u8; 64 * 4096];
    disk[3..11].copy_from_slice(b"NTFS    ");
    disk[0x0B..0x0D].copy_from_slice(&512u16.to_le_bytes());
    disk[0x0D] = 8;
    disk[0x28..0x30].copy_from_slice(&512u64.to_le_bytes());
    disk[0x30] = 4;
    disk[0x38] = 30;
    disk[0x40] = 0xF6;
    disk[0x44] = 1;
    disk[510] = 0x55;
    disk[511] = 0xAA;
    // $MFT dài 3 cluster (12 record): cluster 4 trong record 0, cluster 10-11 ở record 1.
    let size = 3 * 4096;
    let zero = record(0, &attribute(0, size, &[0x11, 1, 4, 0]));
    let one = record(1 << 48, &attribute(1, 0, &[0x11, 2, 10, 0]));
    disk[4 * 4096..4 * 4096 + 1024].copy_from_slice(&zero);
    disk[4 * 4096 + 1024..4 * 4096 + 2048].copy_from_slice(&one);

    let source = Memory(disk);
    let volume = Volume::open(&source, 0).unwrap();
    assert_eq!(volume.record_count, 12);
    assert!(!volume.mft_truncated);
}
