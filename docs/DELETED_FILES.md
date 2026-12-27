# File đã xóa (Milestone 3, bản đầu)

- Nguồn 1: MFT record không còn in-use, đường dẫn dựng lại qua tham chiếu cha có kiểm sequence.
  Chuỗi cha đứt thì đường dẫn bắt đầu bằng $Orphan.
- Nguồn 2: entry trong $INDEX_ROOT / INDX, gồm cả slack. Chỉ nhận entry trỏ cha về đúng thư mục
  đang đọc. Khi record đã bị dùng lại, kết quả là MetadataOnly: chỉ có tên và kích thước.
- tests/deleted_e2e.py: việc xóa do ntfs-3g thực hiện, chưa phải Windows.

Chưa làm: $UsnJrnl, $LogFile, carving nội dung, giữ timestamp, gộp trùng giữa hai nguồn khi
file đã bị đổi tên trước khi xóa.
