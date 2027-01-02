# Recycle Bin (Milestone 2, bản đầu)

## Cách ghép $I/$R
Cùng thư mục cha (số record và sequence) và cùng phần tên sau $I/$R, đúng một $I và một $R.
Kích thước lệch thì hạ xuống Unverified. Trùng nhiều ứng viên thì không ghép.

## Mức kết quả
- Complete: nội dung resident trong MFT record, hoặc checksum của file khớp (kiểm sau khi đọc).
- Unverified: đủ data run nhưng không có gì xác nhận nội dung, kể cả record đang dùng và
  cluster đã cấp phát lại (cấp phát lại không chứng minh đã ghi đè).
- Partial: thiếu data run hoặc có vùng không đọc được. Corrupted: checksum không khớp.
- ContentOnly: có $R, không có $I. MetadataOnly: chỉ còn thông tin.

## Kiểm thử
- tests/recycle_e2e.py: NTFS thật (mkntfs + ntfs-3g); thư mục Recycle Bin do script dựng.
  Empty Recycle Bin được MÔ PHỎNG (tắt in-use, tăng sequence, trả cluster trong $Bitmap).
- tests/fuzz_image.py: 2000 biến thể hỏng của boot/MFT, không panic, không quá 20 giây.

## Chưa làm
- Chưa thử với image do Windows tạo. Hành vi xóa thật của Windows chưa được xác nhận.
- Record $I/$R đã bị dùng lại: chưa tìm qua INDX slack, $LogFile, $UsnJrnl, carving $I.
- $ATTRIBUTE_LIST non-resident chưa được đọc trực tiếp (extension record được tìm qua
  tham chiếu base khi quét). $MFT quá phân mảnh chỉ quét được một phần (có cảnh báo).
- File nén, EFS, alternate data stream: chưa hỗ trợ.
- Chưa giữ lại timestamp khi khôi phục; chưa khôi phục thư mục rỗng.
- Chưa kiểm tra thư mục đích có nằm cùng thiết bị nguồn (chỉ nhận file image).
- Chưa đo hiệu năng và RAM trên ổ lớn.
