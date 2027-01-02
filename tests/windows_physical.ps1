# fz-storage-test trên một VHD cố định gắn thành PhysicalDrive. Cần quyền quản trị.
# Chỉ ghi lên VHD do chính script này tạo, không đụng đĩa khác.
param([string]$Exe = "target/release/fz-storage-test.exe", [string]$Work = "$env:RUNNER_TEMP/fz-physical")
$ErrorActionPreference = "Stop"
[Console]::OutputEncoding = [Text.UTF8Encoding]::new()
$env:PYTHONUTF8 = "1"
$Exe = (Resolve-Path $Exe).Path
$Reports = Join-Path (Split-Path $Exe) "fz-reports"
New-Item -ItemType Directory -Force $Work | Out-Null
$vhd = Join-Path $Work "nguon.vhd"
$copy = Join-Path $Work "banchep.vhd"
$script:failed = @()

function Check([string]$name, [bool]$ok) {
    Write-Host "$(if ($ok) {'ĐẠT '} else {'HỎNG'}) $name"
    if (-not $ok) { $script:failed += $name }
}
function DiskPart-Run([string[]]$lines) {
    $file = Join-Path $Work "diskpart.txt"
    Set-Content $file $lines -Encoding ascii
    $out = diskpart /s $file
    if ($LASTEXITCODE) { throw "diskpart: $out" }
}
function Menu([string[]]$keys) {
    $in = Join-Path $Work "in.txt"; $out = Join-Path $Work "out.txt"
    Set-Content $in ($keys + "0") -Encoding ascii
    cmd /c "`"$Exe`" < `"$in`" > `"$out`" 2>&1"
    $text = Get-Content $out -Raw -Encoding utf8
    # Bỏ phần menu lặp lại cho log gọn.
    Write-Host (($text -replace "(?s)=+ FZ STORAGE TEST =+.*?quay lại menu\.", "---") -replace "\r[^\n]*(?=\r)", "")
    $text
}
function Payload-Hash([string]$path) {
    python -c "import hashlib,sys; d=open(sys.argv[1],'rb').read(); print(hashlib.sha256(d[:-512]).hexdigest())" $path
}

DiskPart-Run @("create vdisk file=`"$vhd`" maximum=256 type=fixed", "attach vdisk",
    "create partition primary", "format fs=ntfs quick label=FZPHYS", "assign letter=T")
Start-Sleep 3
1..50 | ForEach-Object { Set-Content "T:\tep$_.txt" ("du lieu thu $_ " * 500) }
Write-VolumeCache -DriveLetter T
DiskPart-Run @("select vdisk file=`"$vhd`"", "detach vdisk")
Copy-Item $vhd $copy
$expected = Payload-Hash $copy

# A: gắn chỉ đọc (Windows không ghi được), đối chiếu với bản chép.
DiskPart-Run @("select vdisk file=`"$vhd`"", "attach vdisk readonly")
Start-Sleep 5
$n = (Get-DiskImage -ImagePath $vhd).Number
$sys = (Get-Partition -DriveLetter C).DiskNumber
Write-Host "=== đĩa VHD $n, đĩa hệ thống $sys"
$text = Menu @("1", "2", "$n")
Check "liệt kê thấy đĩa VHD và đĩa hệ thống được đánh dấu" ($text -match "Disk $n " -and $text -match "Disk $sys [^\n]*HỆ THỐNG")
$text = Menu @("3", "$sys")
Check "đĩa hệ thống không mở nếu chưa xác nhận riêng" ($text -match "CẢNH BÁO: đây là đĩa hệ thống" -and $text -notmatch "Kết quả:")
$text = Menu @("3", "$sys", "HETHONG", "c", "4", "$sys", "HETHONG", "", "c")
Check "đĩa hệ thống đọc được sau khi xác nhận" (([regex]::Matches($text, "Kết quả: PASS")).Count -eq 2)
# Quét thử volume Windows đang chạy (không lưu file).
$text = Menu @("11", "$sys", "HETHONG", "2", "", "c", "")
Check "mục 11 đọc được đĩa hệ thống" ($text -match "Tìm thấy \d+ mục|Chọn volume")
$text = Menu @("3", "$n", "c", "4", "$n", "", "c", "5", "$n", "c", "6", "$n", "", "c",
    "7", "$n", "c", "8", "$n", "c", "9", "$n", $copy, "c")
Check "7 bài kiểm tra đều PASS" ((([regex]::Matches($text, "Kết quả: PASS")).Count -eq 7) -and $text -notmatch "Kết quả: FAIL")
Check "SHA-256 của thiết bị khớp file VHD" ($text.Contains($expected))
DiskPart-Run @("select vdisk file=`"$vhd`"", "detach vdisk")

# B: gắn ghi được nhưng Offline: băm, chạy các bài đọc, băm lại.
DiskPart-Run @("select vdisk file=`"$vhd`"", "attach vdisk")
Start-Sleep 5
$n = (Get-DiskImage -ImagePath $vhd).Number
Set-Disk -Number $n -IsOffline $true
Start-Sleep 3
$text = Menu @("8", "$n", "c", "3", "$n", "c", "5", "$n", "c", "6", "$n", "", "c", "7", "$n", "c", "8", "$n", "c")
$hashes = [regex]::Matches($text, "SHA-256: ([0-9a-f]{64})") | ForEach-Object { $_.Groups[1].Value }
Check "đọc được đĩa Offline" ($text -match "Trạng thái: Offline" -and $text -notmatch "Kết quả: FAIL")
Check "mã băm thiết bị trước và sau khi kiểm tra giống nhau" ($hashes.Count -ge 2 -and $hashes[0] -eq $hashes[-1])
Set-Disk -Number $n -IsOffline $false
Start-Sleep 5

# C: thư mục báo cáo trên chính đĩa nguồn, trực tiếp và qua junction.
$letter = (Get-Partition -DiskNumber $n | Where-Object DriveLetter | Select-Object -First 1).DriveLetter
Remove-Item -Recurse -Force $Reports -ErrorAction SilentlyContinue
$junction = $Reports
New-Item -ItemType Junction -Path $junction -Target "${letter}:\" | Out-Null
$text = Menu @("3", "$n", "${letter}:\bao-cao", "")
Check "từ chối báo cáo qua junction và trực tiếp trên đĩa nguồn" (
    ([regex]::Matches($text, "chính đĩa nguồn")).Count -ge 2 -and $text -notmatch "Kết quả:")
Check "không tạo gì trên đĩa nguồn" (-not (Test-Path "${letter}:\bao-cao") -and -not (Get-ChildItem "${letter}:\" -Filter "*.txt" | Where-Object Name -like "*disk*"))
cmd /c rmdir "$junction"
DiskPart-Run @("select vdisk file=`"$vhd`"", "detach vdisk")
Remove-Item $vhd, $copy

# D: xoá vào Thùng rác rồi Empty, quét thẳng PhysicalDrive (mục 11) và chấm điểm.
Add-Type -AssemblyName Microsoft.VisualBasic
$vhd = Join-Path $Work "rac.vhd"
$originals = Join-Path $Work "goc"
$out = Join-Path $Work "cuu"
DiskPart-Run @("create vdisk file=`"$vhd`" maximum=512 type=fixed", "attach vdisk",
    "create partition primary", "format fs=ntfs quick label=FZRAC", "assign letter=T")
Start-Sleep 3
New-Item -ItemType Directory -Force "$originals\Dự án" | Out-Null
$random = [Random]::new(5)
1..30 | ForEach-Object {
    $data = [byte[]]::new(200 + $_ * 7000)
    $random.NextBytes($data)
    [IO.File]::WriteAllBytes("$originals\Dự án\tệp $_.dat", $data)
}
Copy-Item -Recurse "$originals\Dự án" "T:\Dự án"
Write-VolumeCache -DriveLetter T
Start-Sleep 3
[Microsoft.VisualBasic.FileIO.FileSystem]::DeleteDirectory("T:\Dự án", "OnlyErrorDialogs", "SendToRecycleBin")
Write-VolumeCache -DriveLetter T
Start-Sleep 3
Clear-RecycleBin -DriveLetter T -Force
Write-VolumeCache -DriveLetter T
Start-Sleep 5
$n = (Get-DiskImage -ImagePath $vhd).Number
Set-Disk -Number $n -IsOffline $true
Start-Sleep 3
Remove-Item -Recurse -Force $Reports -ErrorAction SilentlyContinue
$text = Menu @("8", "$n", "c", "11", "$n", "1", "0", "c", $out, $originals, "8", "$n", "c")
Check "mục 11 cứu đủ 30/30 file đã Empty, đúng nội dung và tên" ($text -match "đúng nội dung 30/30, đúng cả tên 30/30")
$hashes = [regex]::Matches($text, "SHA-256: ([0-9a-f]{64})") | ForEach-Object { $_.Groups[1].Value }
Check "báo cáo mục 11 có đường dẫn và trạng thái TRIM" ($text -match "đúng cả đường dẫn 30/30" -and $text -match "TRIM của Windows \(NTFS\): (bật|tắt)" -and $text -match "Thiết bị báo hỗ trợ TRIM: ")
$text -split "`n" | Where-Object { $_ -match "TRIM|Metadata tìm được|phân mảnh|Chấm điểm" } | Write-Host
Check "đĩa không đổi sau khi quét và phục hồi" ($hashes.Count -ge 2 -and $hashes[0] -eq $hashes[-1])

# E: tạo ảnh (mục 12) rồi cứu từ ảnh (mục 13).
$image = Join-Path $Work "anh/rac.img"
$out2 = Join-Path $Work "cuu-tu-anh"
$text = Menu @("12", "$n", $image, "c")
Check "mục 12 tạo ảnh không lỗi đọc" ($text -match "Kết quả: XONG" -and $text -match "Không đọc được: 0 byte" -and (Test-Path "$image.fzmap"))
Check "SHA-256 file ảnh khớp thiết bị" ((Get-FileHash $image -Algorithm SHA256).Hash.ToLower() -eq $hashes[0])
$text = Menu @("13", $image, "1", "0", $out2, $originals)
Check "mục 13 cứu đủ 30/30 file từ ảnh" ($text -match "đúng nội dung 30/30, đúng cả tên 30/30")
Remove-Item -Recurse -Force (Split-Path $image), $out2
Set-Disk -Number $n -IsOffline $false
DiskPart-Run @("select vdisk file=`"$vhd`"", "detach vdisk")
Remove-Item $vhd

if ($script:failed) { throw "không đạt: $($script:failed -join '; ')" }
