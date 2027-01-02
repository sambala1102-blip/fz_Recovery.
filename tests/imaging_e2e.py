#!/usr/bin/env python3
"""Nghiệm thu G1 phía đọc: phục hồi từ ảnh có sector không đọc được (.fzmap).

Bản đồ được viết tay đúng định dạng FZMAP1; phía tạo ảnh được kiểm bằng
`cargo test -p fz-imaging` với nguồn giả lập lỗi. Cần root, FUSE, mkntfs, ntfs-3g.
"""
import csv, hashlib, os, subprocess, sys, tempfile, time, zlib

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
FZ = os.path.join(ROOT, "target", "debug", "fz")
SECTOR = 512
failures = []


def check(label, ok, detail=""):
    print(f"  {'OK  ' if ok else 'FAIL'} {label} {detail}")
    if not ok:
        failures.append(label)


def run(*cmd):
    return subprocess.run(cmd, check=True, capture_output=True, text=True).stdout


def sha_file(path):
    with open(path, "rb") as f:
        return hashlib.sha256(f.read()).hexdigest()


def sealed(body):
    return f"{body}|{zlib.crc32(body.encode()):08x}\n"


def write_map(image, failed):
    """failed: [(lba, số sector)]; phần còn lại là Good. Vùng lỗi trong ảnh là số 0."""
    total = os.path.getsize(image) // SECTOR
    with open(image, "r+b") as f:
        for lba, count in failed:
            f.seek(lba * SECTOR)
            f.write(bytes(count * SECTOR))
    lines = [sealed(f"FZMAP1\t{total * SECTOR}\t{SECTOR}\t4096\tGia\tSN1\t0:-")]
    at = 0
    for lba, count in sorted(failed) + [(total, 0)]:
        if lba > at:
            lines.append(sealed(f"R\t{at}\t{lba - at}\t1\t1\t0\t0\tG\t0\t{(lba - at) * SECTOR}\t-"))
        if count:
            lines.append(sealed(f"R\t{lba}\t{count}\t1\t1\t0\t0\tF\t23\t0\t-"))
        at = lba + count
    with open(image + ".fzmap", "w") as f:
        f.write("".join(lines))


def make(work, files, delete):
    image, point = f"{work}/a.img", f"{work}/mnt"
    with open(image, "wb") as f:
        f.truncate(64 << 20)
    run("mkntfs", "-F", "-Q", "-q", image)
    os.makedirs(point)
    run("ntfs-3g", image, point)
    for name, data in files.items():
        with open(f"{point}/{name}", "wb") as f:
            f.write(data)
    run("sync")
    for name in delete:
        os.remove(f"{point}/{name}")
    run("umount", point)
    time.sleep(1.5)
    return image


def bitmap_lba(image):
    for line in run("ntfsinfo", "-f", "-v", "-i", "6", image).splitlines():
        parts = line.split()
        if len(parts) == 3 and all(p.startswith("0x") for p in parts):
            return int(parts[1], 16) * 8
    raise RuntimeError("không thấy run của $Bitmap")


def recover(image, out):
    r = subprocess.run([FZ, "recover-deleted", image, "--output", out], capture_output=True, text=True)
    rows = {}
    report = f"{out}/fz-report.csv"
    if os.path.exists(report):
        with open(report, encoding="utf-8-sig", newline="") as f:
            rows = {x["original_path"]: x for x in csv.DictReader(f)}
    found = {n: os.path.join(d, n) for d, _, names in os.walk(out) for n in names}
    return r, rows, found


files = {"hong.bin": os.urandom(100_000), "lanh.bin": os.urandom(100_000)}
with tempfile.TemporaryDirectory() as work:
    print("Một sector hỏng nằm giữa file đã xoá")
    image = make(work, files, list(files))
    with open(image, "rb") as f:
        at = f.read().find(files["hong.bin"][40960:40960 + 4096])
    check("tìm được dữ liệu trong ảnh", at > 0)
    write_map(image, [(at // SECTOR, 1)])
    before = sha_file(image)
    r, rows, found = recover(image, f"{work}/out")
    row = rows.get("hong.bin", {})
    check("file hỏng là Partial", row.get("status") == "Partial", str(row.get("status")))
    check("báo đúng khoảng không đọc được", row.get("unread_ranges") == "40960+512", str(row.get("unread_ranges")))
    if "hong.bin" in found:
        got = open(found["hong.bin"], "rb").read()
        want = bytearray(files["hong.bin"])
        want[40960:41472] = bytes(512)
        check("phần đọc được đúng byte, phần hỏng là 0", got == bytes(want))
    else:
        check("file hỏng được ghi ra", False, r.stderr)
    good = "lanh.bin" in found and open(found["lanh.bin"], "rb").read() == files["lanh.bin"]
    check("file lành khớp bản gốc", good)
    check("file lành không bị gắn Partial", rows.get("lanh.bin", {}).get("status") not in (None, "Partial"))
    check("ảnh nguồn không đổi", sha_file(image) == before)

with tempfile.TemporaryDirectory() as work:
    print("Sector $Bitmap mô tả các file đã xoá không đọc được")
    image = make(work, files, list(files))
    with open(image, "rb") as f:
        whole = f.read()
    sectors = {whole.find(d[:4096]) // 4096 // (SECTOR * 8) for d in files.values()}
    write_map(image, [(bitmap_lba(image) + n, 1) for n in sorted(sectors)])
    r, rows, found = recover(image, f"{work}/out")
    for name, data in files.items():
        ok = name in found and open(found[name], "rb").read() == data
        check(f"{name} vẫn cứu được đúng byte", ok, r.stderr)
        status = rows.get(name, {}).get("status")
        check(f"{name} không được nói là còn trống", rows.get(name, {}).get("allocation") != "Free", str(status))

with tempfile.TemporaryDirectory() as work:
    print("Bản đồ hỏng thì từ chối")
    image = make(work, files, list(files))
    write_map(image, [])
    with open(image + ".fzmap", "r+") as f:
        f.write("X")
    r, rows, found = recover(image, f"{work}/out")
    check("mã thoát khác 0 và không ghi gì", r.returncode != 0 and not found, r.stderr.strip())

print("KẾT QUẢ:", "KHÔNG ĐẠT" if failures else "ĐẠT")
sys.exit(1 if failures else 0)
