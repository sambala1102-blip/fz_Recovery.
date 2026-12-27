#!/usr/bin/env bash
# Đối chiếu `fz info` với ntfsinfo trên image do mkntfs tạo (Linux, cần ntfs-3g).
# Không thay thế cho bộ image tạo từ Windows.
set -euo pipefail
cd "$(dirname "$0")/.."
FZ=target/release/fz
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
fail=0

check() { # tên, mong đợi, thực tế
    if [[ -n "$2" && "$2" == "$3" ]]; then echo "  OK   $1 = $3"
    else echo "  FAIL $1: ntfsinfo='$2' fz='$3'"; fail=1; fi
}

for spec in "512 4096 64M" "512 512 32M" "512 65536 256M" "4096 4096 256M"; do
    read -r ss cs size <<<"$spec"
    img="$work/$ss-$cs.img"
    truncate -s "$size" "$img"
    mkntfs -F -q -s "$ss" -c "$cs" -p 0 -H 0 -S 0 "$img" >/dev/null
    for i in $(seq 1 200); do
        printf 'x' >"$work/f"
        ntfscp -f "$img" "$work/f" "tệp thử nghiệm số $i.txt" >/dev/null
    done
    before=$(sha256sum "$img" | cut -d' ' -f1)
    echo "sector=$ss cluster=$cs"
    out=$("$FZ" info "$img")
    meta=$(ntfsinfo -f -m "$img")
    mft=$(ntfsinfo -f -v -i 0 "$img")
    get() { awk -F': ' -v k="$1" '$1==k{print $2}' <<<"$out"; }
    ref() { awk -F': ' -v k="$1" '{sub(/^[ \t]+/,"",$1)} $1==k{print $2; exit}' <<<"$meta"; }
    check sector_size "$(ref 'Sector Size')" "$(get bytes_per_sector)"
    check cluster_size "$(ref 'Cluster Size')" "$(get cluster_size)"
    check record_size "$(ref 'MFT Record Size')" "$(get record_size)"
    check backup_boot "khớp" "$(get backup_boot)"
    theirs=""
    while read -r v l n; do theirs+="$((v)):$((l)):$((n)) "; done < <(awk '
        /^Dumping attribute/{data=($4=="(0x80)")}
        data && NF==3 && $1 ~ /^0x/ {print $1, $2, $3}' <<<"$mft")
    ours=$(sed -nE 's/^mft_run: vcn=([0-9]+) lcn=Some\(([0-9]+)\) clusters=([0-9]+)$/\1:\2:\3/p' <<<"$out" | tr '\n' ' ')
    check mft_runs "$theirs" "$ours"
    check source_unchanged "$before" "$(sha256sum "$img" | cut -d' ' -f1)"
done

echo "volume tại offset 1 MiB"
dd if="$work/512-4096.img" of="$work/disk.img" bs=1M seek=1 status=none
check offset_parse "$("$FZ" info "$work/512-4096.img")" "$("$FZ" info "$work/disk.img" --offset 1048576)"
if "$FZ" info "$work/disk.img" 2>/dev/null; then echo "  FAIL offset 0 phải bị từ chối"; fail=1
else echo "  OK   offset 0 bị từ chối"; fi

exit $fail
