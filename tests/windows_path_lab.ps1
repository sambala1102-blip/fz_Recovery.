# Xoá hẳn file theo nhiều cách rồi đo xem tên và đường dẫn còn ở đâu. TRIM để mặc định.
param([string]$Fz = "target/release/fz.exe", [string]$Work = "$env:RUNNER_TEMP/fz-path")
$ErrorActionPreference = "Stop"
$env:PYTHONUTF8 = "1"
$Fz = (Resolve-Path $Fz).Path
$Lab = (Resolve-Path "tests/windows_path_lab.py").Path
New-Item -ItemType Directory -Force $Work | Out-Null
Add-Type -AssemblyName Microsoft.VisualBasic
fsutil behavior query DisableDeleteNotify

function DiskPart-Run([string[]]$lines) {
    $script = Join-Path $Work "diskpart.txt"
    Set-Content $script $lines -Encoding ascii
    $out = diskpart /s $script
    if ($LASTEXITCODE) { throw "diskpart: $out" }
}

$tops = "T:\Tài liệu", "T:\Ảnh gia đình", "T:\Kế toán"
$cases = @(
    @{ Id = "A"; Name = "PowerShell Remove-Item"; Usn = $false; After = 0
       Act = { Remove-Item -LiteralPath $tops -Recurse -Force } }
    @{ Id = "B"; Name = "Shift+Delete kiểu Explorer (shell API)"; Usn = $false; After = 0
       Act = { $tops | ForEach-Object { [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteDirectory($_, "OnlyErrorDialogs", "DeletePermanently") } } }
    @{ Id = "C"; Name = "cmd rd /s /q"; Usn = $false; After = 0
       Act = { $tops | ForEach-Object { cmd /c rd /s /q "$_" } } }
    @{ Id = "D"; Name = "shell API, USN journal bật"; Usn = $true; After = 0
       Act = { $tops | ForEach-Object { [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteDirectory($_, "OnlyErrorDialogs", "DeletePermanently") } } }
    @{ Id = "E"; Name = "shell API, USN bật, sau đó ghi thêm 1500 file"; Usn = $true; After = 1500
       Act = { $tops | ForEach-Object { [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteDirectory($_, "OnlyErrorDialogs", "DeletePermanently") } } }
    @{ Id = "F"; Name = "shell API, không USN, sau đó ghi thêm 1500 file"; Usn = $false; After = 1500
       Act = { $tops | ForEach-Object { [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteDirectory($_, "OnlyErrorDialogs", "DeletePermanently") } } }
)

foreach ($c in $cases) {
    Write-Host "=== $($c.Id): $($c.Name)"
    $vhd = Join-Path $Work "$($c.Id).vhd"
    $before = Join-Path $Work "$($c.Id)-truoc.vhd"
    $list = Join-Path $Work "$($c.Id).json"
    DiskPart-Run @("create vdisk file=`"$vhd`" maximum=512 type=fixed", "attach vdisk",
        "create partition primary", "format fs=ntfs quick label=FZTEST", "assign letter=T")
    Start-Sleep 3
    if ($c.Usn) { fsutil usn createjournal m=33554432 a=4194304 T: | Out-Null }
    $ErrorActionPreference = "Continue"
    fsutil usn queryjournal T: 2>&1 | Select-Object -First 1 | Write-Host
    $ErrorActionPreference = "Stop"
    python $Lab make "T:\" $list
    Write-VolumeCache -DriveLetter T
    Start-Sleep 5
    DiskPart-Run @("select vdisk file=`"$vhd`"", "detach vdisk")
    Copy-Item $vhd $before
    DiskPart-Run @("select vdisk file=`"$vhd`"", "attach vdisk")
    Start-Sleep 5
    & $c.Act
    Write-VolumeCache -DriveLetter T
    if ($c.After) {
        Start-Sleep 5
        python $Lab fill "T:\Mới" $c.After
        Write-VolumeCache -DriveLetter T
    }
    Start-Sleep 8
    DiskPart-Run @("select vdisk file=`"$vhd`"", "detach vdisk")

    $scan = & $Fz scan-partitions $vhd
    $offset = [regex]::Match(($scan -join "`n"), "--offset (\d+)").Groups[1].Value
    $out = Join-Path $Work "out-$($c.Id)"
    & $Fz recover-deleted $vhd --offset $offset --output $out 2>$null | Out-Null
    python $Lab analyze $before $vhd $list (Join-Path $out "fz-report.csv")
    Remove-Item $vhd, $before
}
