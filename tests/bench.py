#!/usr/bin/env python3
"""Đo thời gian, RAM và số lần đọc của các lệnh quét trên image nhiều file.

Cần root + FUSE, mkntfs, ntfs-3g, strace. Build trước: cargo build --release -p fz-cli
    python3 tests/bench.py make <thư mục> [số file]   # tạo image một lần
    python3 tests/bench.py run <thư mục>
"""
import os
import re
import resource
import shutil
import subprocess
import sys
import time

FZ = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "target", "release", "fz")


def make(work, count):
    os.makedirs(work, exist_ok=True)
    live, formatted = f"{work}/live.img", f"{work}/formatted.img"
    with open(live, "wb") as f:
        f.truncate(2 << 30)
    subprocess.run(["mkntfs", "-F", "-Q", "-q", live], check=True, capture_output=True)
    point = f"{work}/mnt"
    os.makedirs(point, exist_ok=True)
    subprocess.run(["ntfs-3g", live, point], check=True)
    folders = 100
    for d in range(folders):
        os.makedirs(f"{point}/d{d}")
        for i in range(count // folders):
            with open(f"{point}/d{d}/tệp {i}.txt", "wb") as f:
                f.write(os.urandom(100 if i % 5 else 5000))
    subprocess.run(["umount", point], check=True)
    time.sleep(5)
    shutil.copy(live, formatted)
    subprocess.run(["mkntfs", "-F", "-Q", "-q", formatted], check=True, capture_output=True)
    wipe(formatted, f"{work}/wiped.img")


def wipe(source, target):
    """Xoá trắng record cũ số 1000..50000 để có nhiều file chỉ còn tên trong INDX."""
    shutil.copy(source, target)
    with open(target, "r+b") as f:
        at = 0
        while chunk := f.read(1 << 20):
            chunk = bytearray(chunk)
            hit = False
            for i in range(0, len(chunk), 1024):
                if chunk[i:i + 4] == b"FILE" and 1000 <= int.from_bytes(chunk[i + 44:i + 48], "little") < 50000:
                    chunk[i:i + 1024] = bytes(1024)
                    hit = True
            if hit:
                f.seek(at)
                f.write(chunk)
                f.seek(at + len(chunk))
            at += len(chunk)


def measure(*args):
    """(giây, MiB đỉnh, số lần read, dòng cuối)"""
    code = ("import resource,subprocess,sys,time;t=time.time();"
            "p=subprocess.run(sys.argv[1:],capture_output=True,text=True);"
            "print(time.time()-t, resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss//1024,"
            "resource.getrusage(resource.RUSAGE_CHILDREN).ru_inblock//2048,p.returncode, p.stdout.strip().splitlines()[-1] if p.stdout.strip() else '')")
    subprocess.run("sync; echo 3 > /proc/sys/vm/drop_caches", shell=True, check=False,
                   stderr=subprocess.DEVNULL)
    out = subprocess.run([sys.executable, "-c", code, *args], capture_output=True, text=True,
                         timeout=900).stdout.split(" ", 4)
    trace = subprocess.run(["strace", "-f", "-c", "-e", "trace=read,pread64", *args],
                           capture_output=True, text=True, timeout=900).stderr
    calls = sum(int(line.split()[3]) for line in trace.splitlines()
                if re.search(r"\b(read|pread64)$", line.strip()))
    return float(out[0]), int(out[1]), int(out[2]), calls, f"exit={out[3]} {out[4].strip()}"


def main():
    if sys.argv[1] == "make":
        make(sys.argv[2], int(sys.argv[3]) if len(sys.argv) > 3 else 100_000)
        return
    work = sys.argv[2]
    cases = [("scan-volume", "live"), ("scan-deleted", "live"), ("scan-partitions", "live"),
             ("carve", "live"), ("scan-remnants", "formatted"), ("scan-remnants", "wiped")]
    for command, image in cases:
        seconds, rss, disk, calls, last = measure(FZ, command, f"{work}/{image}.img")
        print(f"{command:16} {image:9} {seconds:7.2f} s {rss:4} MiB RAM {disk:5} MiB đọc đĩa "
              f"{calls:7} lần read  {last[:45]}", flush=True)


main()
