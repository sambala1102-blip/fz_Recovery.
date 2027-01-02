#!/usr/bin/env python3
"""Lỗi khi khôi phục phải được báo ra, không để lại kết quả trông như thành công.

Cần root + FUSE, mkntfs, ntfs-3g. Build trước: cargo build -p fz-cli
"""
import csv
import os
import subprocess
import sys
import tempfile
import time

FZ = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "target", "debug", "fz")
STAMP = 1_600_000_000
failed = []


def check(name, ok):
    print("  OK  " if ok else "  FAIL", name)
    if not ok:
        failed.append(name)


def fz(*args):
    return subprocess.run([FZ, *args], capture_output=True, text=True)


def make(image, size, files):
    with open(image, "wb") as f:
        f.truncate(size)
    subprocess.run(["mkntfs", "-F", "-Q", "-q", image], check=True, capture_output=True)
    point = image + ".mnt"
    os.makedirs(point)
    subprocess.run(["ntfs-3g", image, point], check=True)
    for name, data in files.items():
        path = os.path.join(point, name)
        with open(path, "wb") as f:
            f.write(data)
        os.utime(path, (STAMP, STAMP))
    subprocess.run(["umount", point], check=True)
    time.sleep(1.5)


def read(path):
    with open(path, "rb") as f:
        return f.read()


def tree(root):
    return {f: os.path.join(d, f) for d, _, names in os.walk(root) for f in names}


with tempfile.TemporaryDirectory() as work:
    print("Nguồn bị cụt giữa một file")
    image, out = f"{work}/a.img", f"{work}/out-a"
    data = os.urandom(20_000_000)
    make(image, 64 << 20, {"big.bin": data})
    with open(image, "rb") as f:
        at = f.read().find(data[:4096])
    os.truncate(image, at + 10_000_000)
    r = fz("recover-volume", image, "--output", out)
    names = tree(out)
    check("mã thoát khác 0", r.returncode == 1)
    kept = read(names["big.bin"]) if "big.bin" in names else b""
    folder = os.path.relpath(names.get("big.bin", out), out).split(os.sep)[0]
    check("file nằm trong partial/", folder == "partial")
    check("phần đọc được còn đúng byte", len(kept) == len(data) and kept[:9_000_000] == data[:9_000_000])
    check("phần không đọc được là số 0", kept[-1_000_000:] == bytes(1_000_000))
    with open(f"{out}/fz-report.csv", encoding="utf-8-sig", newline="") as f:
        row = next(x for x in csv.DictReader(f) if x["original_path"] == "big.bin")
    check("báo cáo ghi Partial và khoảng không đọc được",
          row["status"] == "Partial" and "+" in row["unread_ranges"])

    print("Tên tiếng Việt rất dài")
    image, out = f"{work}/b.img", f"{work}/out-b"
    make(image, 64 << 20, {"ệ" * 120 + ".txt": b"x" * 2000})
    r = fz("recover-volume", image, "--output", out)
    written = [n for n in tree(out) if n.endswith(".txt")]
    check("mã thoát 0", r.returncode == 0)
    check("file được ghi, giữ phần mở rộng", len(written) == 1 and written[0].startswith("ệ"))

    print("Thời gian file sau quick format")
    image, out = f"{work}/c.img", f"{work}/out-c"
    make(image, 128 << 20, {f"f{i}.bin": os.urandom(20000) for i in range(30)})
    subprocess.run(["mkntfs", "-F", "-Q", "-q", image], check=True, capture_output=True)
    fz("recover-remnants", image, "--output", out)
    files = [p for n, p in tree(out).items() if n.endswith(".bin")]
    check("đủ 30 file", len(files) == 30)
    check("giữ thời gian sửa", all(int(os.path.getmtime(p)) == STAMP for p in files))

print("KẾT QUẢ:", "KHÔNG ĐẠT" if failed else "ĐẠT")
sys.exit(1 if failed else 0)
