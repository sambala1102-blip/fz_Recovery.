# Tính năng NTFS bổ sung

- File nén LZNT1 (cluster tối đa 4 KiB). File mã hoá EFS chưa hỗ trợ.
- $MFT phân mảnh vượt quá record 0: nối run từ extension record của $MFT (chỉ có unit test
  trên volume dựng trong bộ nhớ, chưa có image thật).
- Thời gian sửa đổi được gắn lại cho file khôi phục; thời gian tạo chỉ gắn trên Windows
  (nhánh này chưa được build hay chạy thử). fz-report.csv ghi created/modified/deleted (UTC).
- Record đã xóa mất $FILE_NAME: thử tên từ index thư mục (khớp record + sequence), rồi từ phần
  dư của MFT record. Không có hoặc mâu thuẫn thì đặt vào $Orphan.
- MP4/MOV carving: đi theo box, kiểm stco/co64 trỏ vào mdat; chỉ video liền mạch.
