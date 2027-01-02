# Format nhầm (Milestone 5, bản đầu)

- Tìm volume còn mở được, rồi quét mọi vị trí bội số 512 byte tìm FILE record và INDX nằm
  ngoài $MFT của các volume đó.
- Gom record theo vị trí gốc $MFT. Hình học volume cũ được kiểm bằng INDX của thư mục cũ;
  nếu không kiểm được thì chỉ nhận boot sector đặt $MFT đúng vị trí và ghi rõ là giả định.
- Tên thư mục đã mất record được lấy từ INDX; không còn thì đặt vào $Orphan\dir-N.
- Cluster mà filesystem hiện tại đã cấp phát chỉ được ghi chú (cột allocation), file vẫn là
  Unverified cho tới khi kiểm nội dung: cấp phát lại không chứng minh đã ghi đè.

## Thử nghiệm (tests/format_e2e.py, mkntfs -Q, chưa phải Windows)
Xem kết quả khi chạy script; image 96 MiB, 164 file.

## Giới hạn
- "Complete" chỉ áp dụng cho dữ liệu resident: đó là nội dung record cũ còn giữ, không chứng
  minh được là phiên bản cuối cùng của file.
- File phân mảnh nặng có extension record đã mất: chỉ Partial hoặc không đọc được.
- $MFT cũ bị phân mảnh mà một đoạn không có thư mục nào: chưa xác định được hình học.
- File trùng lặp do bản sao record cũ (ví dụ $MFT từng di chuyển) chưa được gộp.
- Chưa carving theo nội dung; chưa xét TRIM; chưa đo tốc độ và RAM trên đĩa lớn
  (quét hai lượt, record giữ trong RAM, giới hạn 4 triệu record).
