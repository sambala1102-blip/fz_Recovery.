# FZ Recovery (bản thử nghiệm)

Phục hồi dữ liệu NTFS. **Nguyên mẫu, chưa dùng để cứu dữ liệu thật.**
`fz` chỉ đọc **file image**, chưa đọc ổ đĩa vật lý.

## Lấy fz.exe
Vào tab **Actions** → lần chạy "Build Windows" mới nhất → mục **Artifacts** → `fz-windows-x64`.

## Tạo image để test (không cần phần mềm ngoài)
1. `diskmgmt.msc` → Action → Create VHD → định dạng **VHD**, **Fixed size**, ví dụ 2 GB.
   Không dùng VHDX hay dynamic.
2. Initialize Disk → New Simple Volume → NTFS, ví dụ ổ `T:`.
3. Chép file mẫu vào (tên tiếng Việt, nhiều thư mục, file lớn), rồi ghi danh sách chuẩn
   ra **ổ khác**:

       Get-ChildItem T:\ -Recurse -File | Get-FileHash | Export-Csv C:\fz-test\goc.csv -NoTypeInformation -Encoding UTF8

4. Làm một tình huống: xóa vào Recycle Bin; hoặc Empty Recycle Bin; hoặc Shift+Delete;
   hoặc `format T: /FS:NTFS /Q`.
5. Đợi vài giây, chuột phải vào đĩa → **Detach VHD**. File `.vhd` chính là image.

## Chạy
Volume nằm trong VHD nên trước tiên tìm offset:

    .\fz.exe scan-partitions C:\fz-test\test.vhd

Dùng số offset ở dòng "dùng: --offset N":

    .\fz.exe scan-recycle    C:\fz-test\test.vhd --offset N
    .\fz.exe recover-recycle C:\fz-test\test.vhd --offset N --output C:\fz-test\ra-recycle
    .\fz.exe recover-deleted C:\fz-test\test.vhd --offset N --output C:\fz-test\ra-deleted
    .\fz.exe recover-remnants C:\fz-test\test.vhd --output C:\fz-test\ra-format
    .\fz.exe carve C:\fz-test\test.vhd --output C:\fz-test\ra-carve

So kết quả: cột `sha256` trong `fz-report.csv` với cột `Hash` trong `goc.csv`.

## Lỗi đã biết (chưa sửa)
- Ghi file thất bại vẫn thoát mã 0: xem cảnh báo trên màn hình.
- Lỗi đọc giữa chừng để lại file cụt trong thư mục kết quả.
- Không chặn ghi kết quả lên ổ nguồn: luôn chọn `--output` ở ổ khác.
- `recover-remnants` không giữ thời gian file.
