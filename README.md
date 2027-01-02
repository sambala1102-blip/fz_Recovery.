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

Sau quick format, file mất record chỉ còn tên được ghép nội dung theo đúng kích thước và loại (chỉ khi cả hai phía
đều duy nhất). Chúng nằm trong thư mục `unverified_content`, trạng thái `Unverified`: hãy mở kiểm tra từng file.

So kết quả: cột `sha256` trong `fz-report.csv` với cột `Hash` trong `goc.csv`.

## Kiểm tra đọc ổ đĩa vật lý (fz-storage-test.exe)

Mục 1–10 kiểm tra tầng đọc thiết bị. Mục 11 tìm và phục hồi file đã xoá trên volume NTFS. Mục 12 tạo ảnh đĩa,
mục 13 phục hồi từ ảnh đó. `fz.exe` chưa đọc ổ thật.

1. Tải `fz-windows-x64` từ tab Actions, giải nén vào một ổ **không phải** ổ sẽ test.
2. Chuột phải `fz-storage-test.exe`, chọn **Run as administrator**.
3. Chọn số trong menu, rồi chọn đĩa theo số. Gõ `c` để xác nhận. Ctrl+C dừng bài đang chạy.

Mục 11 ghi vào báo cáo: TRIM của Windows và của thiết bị (chỉ truy vấn, không đổi gì), số phút từ lúc
xoá (bạn nhập), và kết quả từng file (chỉ còn metadata / toàn số 0 / mất một phần / đọc được / khớp
SHA-256). Muốn chấm đúng đường dẫn, "thư mục bản gốc" phải chứa cây thư mục giống lúc ở trên ổ test:
ví dụ file `E:\DuAn\a.docx` thì bản gốc là `D:\goc\DuAn\a.docx`, và bạn nhập `D:\goc`.
Không cần tắt TRIM.

Chương trình chỉ mở đĩa với quyền đọc. Nó từ chối đĩa không nhận dạng chắc chắn được.
Đĩa hệ thống chỉ mở sau khi bạn gõ `HETHONG`. Ổ Windows bật BitLocker thì chưa đọc được.
Báo cáo nằm trong `fz-reports` cạnh file exe; nếu thư mục đó ở trên đĩa đang test thì chương trình hỏi thư mục khác.
Windows vẫn có thể tự ghi lên đĩa đang Online. Muốn mã băm giữ nguyên giữa hai lần đo, hãy tự đặt đĩa
Offline trước (Disk Management, hoặc `diskpart`: `select disk N`, `offline disk`). USB Flash thường không cho đặt Offline.

Thứ tự nên chạy cho mỗi thiết bị: 1, 2, 3, 4, 5, 6, rồi 8 hai lần (hai mã băm phải giống nhau), sau cùng 7.

Mục 9 so file image với đĩa. Với VHD: tạo VHD **cố định**, chép file VHD ra bản thứ hai khi đã gỡ,
gắn lại bản gốc ở chế độ chỉ đọc (`attach vdisk readonly`), rồi so bản chép với đĩa VHD.

### Thử phục hồi file đã xoá (mục 11)

1. Giữ một bản gốc của dữ liệu thử ở ổ khác, rồi chép vào ổ test (NTFS).
2. Xoá vào Thùng rác, Empty, chờ vài giây. Đặt đĩa Offline bằng Disk Management.
3. Mục 11: chọn đĩa, chọn `1` (Thùng rác), gõ `c`.
4. Nhập thư mục lưu mới hoặc trống, **trên ổ khác**. Nhập thư mục bản gốc để chương trình chấm điểm.

SSD đang bật TRIM thường trả về file toàn số 0 sau khi Empty. Muốn so sánh, chạy thêm một lượt đã tắt TRIM:
`fsutil behavior set DisableDeleteNotify NTFS 1` (bật lại bằng `... NTFS 0`), đặt trước khi xoá file.

Đã kiểm chứng: VHD 256 MB trên máy Windows của GitHub. **Chưa xác minh:** SATA, NVMe, USB Flash,
hộp USB-SATA, đĩa sector 4096 thật, rút thiết bị thật khi đang đọc.

### Tạo ảnh đĩa rồi phục hồi từ ảnh (mục 12, 13)

1. Mục 12: chọn đĩa nguồn, nhập đường dẫn file ảnh trên **ổ khác** (ví dụ `E:\anh\usb.img`), gõ `c`.
   Ổ đích phải trống ít nhất bằng cả đĩa nguồn; FAT32 không chứa được file từ 4 GB.
2. Cạnh file ảnh có file `.fzmap` ghi trạng thái từng vùng. Giữ hai file đi cùng nhau, đổi tên thì đổi cả hai:
   thiếu `.fzmap` thì `fz.exe` coi file là ảnh thường và đọc vùng chưa chép được như số 0.
3. Ctrl+C để dừng; chạy lại mục 12 với đúng đĩa và đúng đường dẫn để làm tiếp. Lúc tiếp tục, chương trình
   đối chiếu lại toàn bộ phần đã chép nên sẽ im lặng một lúc trước khi tiến độ chạy tiếp.
4. Mục 13: nhập đường dẫn file ảnh, rồi làm như mục 11. Vùng không đọc được không bị coi là số 0:
   file chạm vào vùng đó mang trạng thái `Partial`. `fz.exe` đọc được ảnh kèm `.fzmap` theo cùng quy tắc.

Giới hạn: mỗi sector lỗi chỉ thử một lần, chưa có lượt đọc lại; chưa có thời gian chờ tối đa cho một lệnh
đọc, nên ổ treo thì chương trình treo theo; ảnh của đĩa đang Online có thể không cùng một thời điểm.

## Quick format: được gì, mất gì
Đo trên VHD do Windows format:
- Ổ có TRIM (SSD, và VHD theo mặc định): dữ liệu đọc ra toàn số 0, không lấy lại được.
- Không TRIM (thường là HDD): 256 record đầu của MFT cũ bị xoá, các file còn lại lấy được nội dung,
  File đã mất record chỉ còn tên.
- Tên thư mục cấp gốc mất hẳn (hiện là `$Orphan\\dir-N`, đổi tên lại bằng tay). Trong phép đo
  cây ba tầng, thư mục con vẫn giữ đúng tên. `$LogFile` bị Windows ghi đè nên không dùng được.

Muốn thử giống HDD bằng VHD, chạy với quyền quản trị trước khi format, và bật lại sau khi xong:

    fsutil behavior set DisableDeleteNotify NTFS 1
    fsutil behavior set DisableDeleteNotify NTFS 0

Lệnh này đổi cài đặt của cả máy. Để thấy kết quả, chép hơn vài trăm file trước khi format.

## Khi có lỗi
- Vùng nguồn không đọc được thì ghi 0 đúng chỗ đó: file mang trạng thái `Partial`, cột
  `unread_ranges` trong `fz-report.csv` ghi offset+độ dài, chương trình thoát mã 1.
- File ghi dở vì lỗi ở đĩa đích mang đuôi `.fz-incomplete`.
- `Complete`: đủ byte, không lỗi đọc, và checksum của chính file khớp (PNG, ZIP, DOCX,
  XLSX, PPTX), hoặc nội dung nằm trong MFT record. `Unverified`: đủ byte theo metadata
  nhưng không có gì xác nhận. `Corrupted`: checksum không khớp; vẫn ghi ra `corrupted/`.
  Cluster bị cấp phát lại chỉ là ghi chú, không tự làm file thành `Corrupted`.
- Sector không đọc được khi quét được báo bằng cảnh báo trên màn hình.

## Giới hạn đã biết
- Chưa kiểm tra `--output` có nằm trên ổ nguồn hay không: luôn chọn ổ khác,
  và **Detach VHD** trước khi chạy.
