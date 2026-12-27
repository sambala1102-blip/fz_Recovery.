# Xóa / tạo lại phân vùng (Milestone 4, bản đầu)

- Đọc MBR (kể cả EBR), GPT chính và GPT backup (kiểm CRC).
- Quét mọi vị trí bội số 512 byte tìm boot sector NTFS; mỗi sector được xét cả hai giả thuyết
  (bản chính, bản backup). Ứng viên được giữ riêng theo (vị trí, serial, kích thước, MFT LCN).
- Confirmed: $MFT đúng chỗ và $Bitmap khớp kích thước volume. MirrorOnly: chỉ còn $MFTMirr.
  BootOnly: chỉ có boot sector.
- recover-volume: khôi phục file in-use của volume cũ. Nội dung non-resident luôn là Unverified.
- tests/partition_e2e.py: ảnh đĩa sfdisk + mkntfs; thao tác phá được mô phỏng bằng ghi byte.

## Giới hạn
- Format/tạo lại cùng vị trí VÀ cùng kích thước ghi đè cả hai boot sector: chỉ thấy volume mới.
  Cần quét FILE record còn sót (Milestone 5).
- Volume MirrorOnly / BootOnly chưa khôi phục được (cũng thuộc Milestone 5).
- Hai volume có kích thước $Bitmap bằng nhau tại cùng vị trí thì phép kiểm không phân biệt được.
- Chưa dùng $MFTMirr / LBA 4096 để quét với bước lớn hơn; chưa đo tốc độ trên đĩa lớn.
