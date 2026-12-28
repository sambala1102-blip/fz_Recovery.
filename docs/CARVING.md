# Carving, kiểm tra và báo cáo (Milestone 6, bản đầu)

- `fz carve` quét mọi biên 512 byte. `--free-only` bỏ qua cluster đang được volume cấp phát.
- Verified: PNG (CRC mọi chunk), ZIP/DOCX/XLSX/PPTX (CRC mọi entry + central directory).
  Structured: JPEG (marker đến EOI), PDF có startxref đúng. Weak: PDF chỉ khớp đầu cuối.
- File có CRC sai không được xuất.
- Ghép mảnh: chỉ PNG, một khoảng hở tối đa 1024 cluster, chỉ nhận khi đúng một lời giải làm
  CRC khớp và phần còn lại của file cũng khớp.
- Mọi lệnh recover-* và carve ghi fz-report.csv (mức, đường dẫn, kích thước, SHA-256, ghi chú).
- SHA-256, CRC-32, DEFLATE tự viết (crate fz-integrity).

## Giới hạn
- Chưa ghép mảnh cho JPEG, ZIP, PDF; chưa hỗ trợ MP4, MOV, video, DOC/XLS cũ, RAR, 7z.
- File nhỏ nằm trong MFT record không nằm ở biên 512 byte nên carving không thấy.
- ZIP hỏng một phần bị bỏ cả file. File lớn hơn 256 MiB bị bỏ.
- Verified chứng tỏ nội dung tự nhất quán, không chứng tỏ là phiên bản người dùng cần.
