# $LogFile giữ được gì sau khi xoá: file mới tạo so với file tạo từ lâu, và ghi thêm sau đó.
param([string]$Fz = "target/release/fz.exe", [string]$Work = "$env:RUNNER_TEMP/fz-log")
$ErrorActionPreference = "Stop"
$env:PYTHONUTF8 = "1"
$Fz = (Resolve-Path $Fz).Path
$Lab = (Resolve-Path "tests/windows_log_lab.py").Path
New-Item -ItemType Directory -Force $Work | Out-Null
Add-Type -AssemblyName Microsoft.VisualBasic

function DiskPart-Run([string[]]$lines) {
    $script = Join-Path $Work "diskpart.txt"
    Set-Content $script $lines -Encoding ascii
    $out = diskpart /s $script
    if ($LASTEXITCODE) { throw "diskpart: $out" }
}
function Attach { DiskPart-Run @("select vdisk file=`"$vhd`"", "attach vdisk"); Start-Sleep 5 }
function Detach { Write-VolumeCache -DriveLetter T; Start-Sleep 8; DiskPart-Run @("select vdisk file=`"$vhd`"", "detach vdisk") }

$cases = @()
foreach ($age in 0, 5000) { foreach ($after in 0, 300, 1500) { $cases += @{ Age = $age; After = $after; Format = $false } } }
$cases += @{ Age = 5000; After = 6000; Format = $false }
$cases += @{ Age = 0; After = 0; Format = $true }

foreach ($c in $cases) {
    Write-Host "=== tạo file khác trước khi xoá: $($c.Age), ghi thêm sau khi xoá: $($c.After), quick format: $($c.Format)"
    $vhd = Join-Path $Work "c.vhd"
    $list = Join-Path $Work "c.json"
    DiskPart-Run @("create vdisk file=`"$vhd`" maximum=4096 type=fixed", "attach vdisk",
        "create partition primary", "format fs=ntfs quick label=FZTEST", "assign letter=T")
    Start-Sleep 3
    cmd /c "chkdsk T: /L:65536" | Select-String "log file" | Write-Host
    python $Lab make "T:\"
    if ($c.Age) { python $Lab fill "T:\Cũ" $c.Age 1 }
    Detach
    python $Lab truth $vhd $list
    Attach
    if ($c.Format) {
        Format-Volume -DriveLetter T -FileSystem NTFS -Confirm:$false | Out-Null
    } else {
        [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteDirectory("T:\Khách hàng", "OnlyErrorDialogs", "DeletePermanently")
        Write-VolumeCache -DriveLetter T
        Start-Sleep 5
        if ($c.After) { python $Lab fill "T:\Mới" $c.After 2 }
    }
    Detach
    $scan = & $Fz scan-partitions $vhd
    $offset = [regex]::Match(($scan -join "`n"), "--offset (\d+)").Groups[1].Value
    $out = Join-Path $Work "out"
    Remove-Item -Recurse -Force $out -ErrorAction SilentlyContinue
    $watch = [Diagnostics.Stopwatch]::StartNew()
    & $Fz recover-deleted $vhd --offset $offset --output $out 2>$null | Out-Null
    Write-Host "quét mất $([int]$watch.Elapsed.TotalSeconds) s"
    python $Lab analyze $vhd $list (Join-Path $out "fz-report.csv")
    Remove-Item $vhd
}
