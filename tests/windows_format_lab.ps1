# Thí nghiệm quick format (TRIM tắt) trên VHD cố định. Cần quyền quản trị.
param([string]$Fz = "target/release/fz.exe", [string]$Work = "$env:RUNNER_TEMP/fz-lab")
$ErrorActionPreference = "Stop"
$env:PYTHONUTF8 = "1"
$Fz = (Resolve-Path $Fz).Path
$Lab = (Resolve-Path "tests/windows_format_lab.py").Path
New-Item -ItemType Directory -Force $Work | Out-Null

function DiskPart-Run([string[]]$lines) {
    $script = Join-Path $Work "diskpart.txt"
    Set-Content $script $lines -Encoding ascii
    $out = diskpart /s $script
    if ($LASTEXITCODE) { throw "diskpart: $out" }
}

fsutil behavior set DisableDeleteNotify NTFS 1 | Out-Null
foreach ($c in @(@{ Id = "G"; Usn = $false }, @{ Id = "H"; Usn = $true })) {
    Write-Host "=== $($c.Id): USN journal $(if ($c.Usn) {'bật'} else {'mặc định'})"
    $vhd = Join-Path $Work "$($c.Id).vhd"
    $before = Join-Path $Work "$($c.Id)-truoc.vhd"
    $list = Join-Path $Work "$($c.Id).json"
    DiskPart-Run @("create vdisk file=`"$vhd`" maximum=2048 type=fixed", "attach vdisk",
        "create partition primary", "format fs=ntfs quick label=FZTEST", "assign letter=T")
    Start-Sleep 3
    if ($c.Usn) { fsutil usn createjournal m=33554432 a=4194304 T: | Out-Null }
    $ErrorActionPreference = "Continue"
    fsutil usn queryjournal T: 2>&1 | Select-Object -First 2 | Write-Host
    $ErrorActionPreference = "Stop"
    python $Lab make "T:\" $list
    Write-VolumeCache -DriveLetter T
    Start-Sleep 5
    DiskPart-Run @("select vdisk file=`"$vhd`"", "detach vdisk")
    Copy-Item $vhd $before
    DiskPart-Run @("select vdisk file=`"$vhd`"", "attach vdisk")
    Start-Sleep 5
    Format-Volume -DriveLetter T -FileSystem NTFS -Confirm:$false | Out-Null
    Start-Sleep 8
    DiskPart-Run @("select vdisk file=`"$vhd`"", "detach vdisk")

    $out = Join-Path $Work "out-$($c.Id)"
    $carve = Join-Path $Work "$($c.Id)-carve.txt"
    & $Fz recover-remnants $vhd --output $out 2>$null | Where-Object { $_ -match "^(tổng|volume)" } | Write-Host
    & $Fz carve $vhd 2>$null | Set-Content $carve -Encoding utf8
    python $Lab analyze $before $vhd $list $out $carve
    Remove-Item $vhd, $before
}
fsutil behavior set DisableDeleteNotify NTFS 0 | Out-Null
