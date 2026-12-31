//! Parser NTFS. Mọi dữ liệu từ đĩa được coi là không đáng tin cậy.

pub mod boot;
pub mod catalog;
pub mod index;
pub mod logfile;
pub mod lznt1;
pub mod name;
pub mod record;
pub mod runs;
pub mod usn;
pub mod volume;
