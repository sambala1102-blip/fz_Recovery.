# FZ Recovery: audit và kế hoạch

## Milestone 0: hiện trạng
Không tìm thấy source FZ Recovery (thư mục làm việc, file đính kèm, danh sách repo GitHub).
Workspace này được viết mới. Nếu có source ở máy riêng, cần đối chiếu trước khi viết tiếp.

## Thứ tự phụ thuộc
    fz-core -> fz-storage -> fz-partition
    fz-core -> fz-ntfs
    fz-ntfs + fz-storage -> fz-recycle-bin, fz-metadata-recovery
    fz-partition + fz-metadata-recovery -> fz-partition-recovery
    -> fz-reconstruction, fz-carving, fz-integrity -> fz-recovery -> fz-cli

Thay đổi so với đề xuất (chờ duyệt): chỉ tạo crate khi có code. `fz-filesystem` hoãn lại
vì mới có một filesystem; trait chung tạo sớm dễ sai.

## Rủi ro kỹ thuật
- SSD có TRIM: dữ liệu đã xóa hoặc format có thể đọc ra toàn 0, không phần mềm nào cứu được.
- Empty Recycle Bin: MFT record và cluster của $I/$R có thể bị tái sử dụng bất cứ lúc nào.
- File vào Recycle Bin bị đổi tên thành $R...; tên gốc chủ yếu nằm ở $I. Nguồn phụ cần
  nghiên cứu: INDX slack, $LogFile, $UsnJrnl ($UsnJrnl chưa có trong chỉ thị, đề xuất thêm).
- $I có hai phiên bản: v1 (Vista đến 8.1) và v2 (Windows 10 trở lên).
- Ghép $I/$R: cùng thư mục SID, cùng hậu tố, kích thước nhất quán, sequence number và
  thời gian trong MFT. Hậu tố có thể bị dùng lại nên chỉ tên thì chưa đủ.
- Quick Format: MFT mới có thể đè lên phần đầu MFT cũ, mất các record đầu.
- Nhiều phiên bản filesystem: phải gắn mỗi record với một volume candidate (serial,
  vị trí MFT), không trộn.
- File nén NTFS và EFS cần xử lý riêng, chưa hỗ trợ.

## File dự kiến theo milestone
| MS | Tạo mới / sửa | Kế hoạch test |
|----|---------------|---------------|
| 1 | fz-ntfs: attr_list.rs, file_name.rs, std_info.rs, index.rs, mft.rs, volume.rs | đối chiếu ntfsinfo; image Windows; fuzz input hỏng |
| 2 | fz-recycle-bin: index_file.rs, pair.rs, recover.rs; lệnh scan-recycle | $I v1/v2, tên tiếng Việt, mất $I hoặc $R, SHA-256 |
| 3 | fz-metadata-recovery: scan.rs, tree.rs, confidence.rs | record tái sử dụng, parent sai sequence, Empty Bin |
| 4 | fz-partition: mbr.rs, gpt.rs; fz-partition-recovery: scan.rs, candidate.rs | GPT chính hỏng, đổi biên, hai filesystem chồng nhau |
| 5 | fz-partition-recovery: remnant.rs; fz-reconstruction | Quick Format có ghi thêm, MFT bị đè một phần |
| 6 | fz-carving, fz-integrity | false positive, file phân mảnh |
| 7 | apps/fz-gui | sau khi engine ổn định |

## Image chuẩn từ Windows
Chưa có. Cần tạo trên Windows (VHD, ghi lại đường dẫn, kích thước, SHA-256). Image mkntfs
trong tests/verify_ntfs.sh không thay thế được.

## Cần chủ dự án quyết định
- SHA-256: tự viết, hay cho phép dùng crate ngoài (quy tắc 2)?
- License: chưa chọn, `publish = false`.
