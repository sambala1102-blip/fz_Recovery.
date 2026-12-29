# Chẩn đoán quick format của Windows trên VHD cố định. Cần quyền quản trị.
param([string]$Fz = "target/release/fz.exe", [string]$Work = "$env:RUNNER_TEMP/fz-diag")
$ErrorActionPreference = "Stop"
$env:PYTHONUTF8 = "1"
$Fz = (Resolve-Path $Fz).Path
$Analyze = (Resolve-Path "tests/windows_format_diag.py").Path
New-Item -ItemType Directory -Force $Work | Out-Null

function DiskPart-Run([string[]]$lines) {
    $script = Join-Path $Work "diskpart.txt"
    Set-Content $script $lines -Encoding ascii
    $out = diskpart /s $script
    if ($LASTEXITCODE) { throw "diskpart: $out" }
}

$cases = @(
    # Cây ba tầng, gần với dữ liệu thật hơn: gốc\nhóm\thư mục\file.
    @{ Id = "F"; MB = 4096; Files = 3000; Trim = $false; Prefix = "Dữ liệu\" }
)

fsutil behavior query DisableDeleteNotify
foreach ($c in $cases) {
    Write-Host "=== $($c.Id): $($c.MB) MB, $($c.Files) file, TRIM $(if ($c.Trim) {'bật'} else {'tắt'})"
    fsutil behavior set DisableDeleteNotify NTFS $(if ($c.Trim) {0} else {1}) | Out-Null
    $vhd = Join-Path $Work "$($c.Id).vhd"
    $before = Join-Path $Work "$($c.Id)-truoc.vhd"
    $list = Join-Path $Work "$($c.Id).txt"
    DiskPart-Run @("create vdisk file=`"$vhd`" maximum=$($c.MB) type=fixed", "attach vdisk",
        "create partition primary", "format fs=ntfs quick label=FZTEST", "assign letter=T")
    Start-Sleep 3

    $random = [Random]::new(1)
    $lines = [Collections.Generic.List[string]]::new()
    $data = [byte[]]::new(6000)
    $hashes = @{}
    foreach ($i in 1..$c.Files) {
        $name = "$($c.Prefix)thư mục $($i % 20)\tệp số $i.dat"
        New-Item -ItemType Directory -Force (Split-Path "T:\$name") | Out-Null
        $random.NextBytes($data)
        [IO.File]::WriteAllBytes("T:\$name", $data)
        $lines.Add([Convert]::ToHexString($data, 0, 16) + "`t" + $name)
        $hashes[$name] = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($data))
    }
    Set-Content $list $lines -Encoding utf8
    Write-VolumeCache -DriveLetter T
    Start-Sleep 5

    # Chụp image trước khi format.
    DiskPart-Run @("select vdisk file=`"$vhd`"", "detach vdisk")
    Copy-Item $vhd $before
    DiskPart-Run @("select vdisk file=`"$vhd`"", "attach vdisk")
    Start-Sleep 5
    Format-Volume -DriveLetter T -FileSystem NTFS -Confirm:$false | Out-Null
    Start-Sleep 8
    DiskPart-Run @("select vdisk file=`"$vhd`"", "detach vdisk")

    python $Analyze $before $vhd $list
    $out = Join-Path $Work "out-$($c.Id)"
    & $Fz recover-remnants $vhd --output $out 2>$null | Where-Object { $_ -match "^(fs\d|tổng|volume)" } | Write-Host
    $got = @()
    if (Test-Path $out) { $got = Get-ChildItem $out -Recurse -File -Filter *.dat }
    $content = @{}
    foreach ($f in $got) { $content[(Get-FileHash -LiteralPath $f.FullName).Hash] = $f.FullName }
    $right = @($hashes.Keys | Where-Object { $content.ContainsKey($hashes[$_]) })
    $placed = @($right | Where-Object { $content[$hashes[$_]].EndsWith("\$_") })
    $tail = @($right | Where-Object { $content[$hashes[$_]].EndsWith("\" + $_.Substring($c.Prefix.Length)) })
    Write-Host "đúng tên + thư mục con (bỏ thư mục gốc): $($tail.Count)/$($c.Files)"
    Write-Host "fz ghi ra $($got.Count) file; đúng nội dung $($right.Count)/$($c.Files), đúng cả đường dẫn $($placed.Count)/$($c.Files)"
    if ($got.Count) { Write-Host "ví dụ đường dẫn: $($got[0].FullName.Substring($out.Length))" }
    if (Test-Path "$out/fz-report.csv") {
        $rows = Import-Csv "$out/fz-report.csv"
        Write-Host "báo cáo: $($rows.Count) dòng, trong đó chỉ còn tên: $(@($rows | Where-Object status -eq 'MetadataOnly').Count)"
    }
    Remove-Item $vhd, $before
}
fsutil behavior set DisableDeleteNotify NTFS 0 | Out-Null
