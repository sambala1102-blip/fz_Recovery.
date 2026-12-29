# Kịch bản trên NTFS do chính Windows tạo, ghi, xoá và format (VHD cố định).
# Cần quyền quản trị. Chỉ đo và báo cáo; chỉ thất bại khi kịch bản không chạy được.
param([string]$Fz = "target/release/fz.exe", [string]$Work = "$env:RUNNER_TEMP/fz-scenarios")
$ErrorActionPreference = "Stop"
$Fz = (Resolve-Path $Fz).Path
New-Item -ItemType Directory -Force $Work | Out-Null
Add-Type -AssemblyName Microsoft.VisualBasic

function DiskPart-Run([string[]]$lines) {
    $script = Join-Path $Work "diskpart.txt"
    Set-Content $script $lines -Encoding ascii
    $out = diskpart /s $script
    if ($LASTEXITCODE) { throw "diskpart: $out" }
}

function New-TestDisk([string]$vhd) {
    DiskPart-Run @("create vdisk file=`"$vhd`" maximum=512 type=fixed", "attach vdisk",
        "create partition primary", "format fs=ntfs quick label=FZTEST", "assign letter=T")
    Start-Sleep 3
}

function Dismount-TestDisk([string]$vhd) {
    Start-Sleep 5
    DiskPart-Run @("select vdisk file=`"$vhd`"", "detach vdisk")
}

# Tạo dữ liệu mẫu, trả về đường dẫn tương đối -> SHA-256.
function Add-Samples {
    $random = [Random]::new(1)
    $files = [ordered]@{
        "Tài liệu\Dự án 2026\báo cáo quý.docx" = 300000
        "Tài liệu\Dự án 2026\ghi chú nhỏ.txt"  = 200
        "Ảnh gia đình\Tết\ảnh 01.jpg"          = 2000000
        "Ảnh gia đình\video dài.mp4"           = 20000000
        "dữ liệu.bin"                          = 5000000
    }
    1..20 | ForEach-Object { $files["Nhiều file\tệp số $_.dat"] = 6000 }
    $hashes = [ordered]@{}
    foreach ($name in $files.Keys) {
        $path = "T:\$name"
        New-Item -ItemType Directory -Force (Split-Path $path) | Out-Null
        $data = [byte[]]::new($files[$name])
        $random.NextBytes($data)
        [IO.File]::WriteAllBytes($path, $data)
        $hashes[$name] = (Get-FileHash -LiteralPath $path).Hash
    }
    Write-VolumeCache -DriveLetter T
    Start-Sleep 3
    $hashes
}

$tops = "T:\Tài liệu", "T:\Ảnh gia đình", "T:\Nhiều file"

function Send-ToRecycleBin {
    foreach ($dir in $tops) {
        [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteDirectory($dir, "OnlyErrorDialogs", "SendToRecycleBin")
    }
    [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteFile("T:\dữ liệu.bin", "OnlyErrorDialogs", "SendToRecycleBin")
    Write-VolumeCache -DriveLetter T
}

$scenarios = @(
    @{ Name = "Shift+Delete"; Command = "recover-deleted"
       Act = { Remove-Item -LiteralPath ($tops + "T:\dữ liệu.bin") -Recurse -Force } }
    @{ Name = "Xoá vào Recycle Bin"; Command = "recover-recycle"; Act = { Send-ToRecycleBin } }
    @{ Name = "Empty Recycle Bin"; Command = "recover-recycle"
       Act = { Send-ToRecycleBin; Start-Sleep 3; Clear-RecycleBin -DriveLetter T -Force } }
    @{ Name = "Empty Recycle Bin (quét metadata)"; Command = "recover-deleted"
       Act = { Send-ToRecycleBin; Start-Sleep 3; Clear-RecycleBin -DriveLetter T -Force } }
    @{ Name = "Quick format"; Command = "recover-remnants"
       Act = { Format-Volume -DriveLetter T -FileSystem NTFS -Confirm:$false | Out-Null } }
    @{ Name = "Xoá phân vùng"; Command = "recover-volume"
       Act = { DiskPart-Run @("select volume T", "delete volume override") } }
)

$report = @("| Tình huống | Đúng nội dung | Đúng cả tên/đường dẫn | Mã thoát |", "| --- | --- | --- | --- |")
$i = 0
foreach ($s in $scenarios) {
    $i++
    $vhd = Join-Path $Work "s$i.vhd"
    $out = Join-Path $Work "out$i"
    Write-Host "=== $($s.Name)"
    New-TestDisk $vhd
    $want = Add-Samples
    & $s.Act
    Dismount-TestDisk $vhd

    $scan = & $Fz scan-partitions $vhd
    $scan | Write-Host
    if ($s.Command -eq "recover-remnants") {
        & $Fz $s.Command $vhd --output $out | Write-Host
    } else {
        $hit = $scan | Select-String -Pattern "--offset (\d+)( --boot-at (\d+))?" | Select-Object -First 1
        if (-not $hit) { $report += "| $($s.Name) | không tìm thấy volume | | |"; continue }
        $g = $hit.Matches[0].Groups
        $where = @("--offset", $g[1].Value)
        if ($g[3].Success) { $where += @("--boot-at", $g[3].Value) }
        & $Fz $s.Command $vhd @where --output $out | Write-Host
    }
    $code = $LASTEXITCODE

    $got = @()
    if (Test-Path $out) {
        $got = Get-ChildItem $out -Recurse -File | Where-Object Name -ne "fz-report.csv" |
            ForEach-Object { @{ Path = $_.FullName; Hash = (Get-FileHash -LiteralPath $_.FullName).Hash } }
    }
    $content = 0; $named = 0
    foreach ($name in $want.Keys) {
        $same = @($got | Where-Object { $_.Hash -eq $want[$name] })
        if ($same.Count) { $content++ }
        if (@($same | Where-Object { $_.Path.EndsWith("\$name") }).Count) { $named++ }
    }
    $report += "| $($s.Name) | $content/$($want.Count) | $named/$($want.Count) | $code |"
    Remove-Item $vhd
}

$report | Write-Host
Set-Content (Join-Path $Work "ket-qua.md") $report -Encoding utf8
if ($env:GITHUB_STEP_SUMMARY) { Add-Content $env:GITHUB_STEP_SUMMARY $report -Encoding utf8 }
