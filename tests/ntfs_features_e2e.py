#!/usr/bin/env python3
"""File nén LZNT1, file phân mảnh nặng ($ATTRIBUTE_LIST) và thời gian gốc trên NTFS thật."""
import csv, hashlib, os, random, shutil, subprocess, sys, tempfile, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
FZ = os.path.join(ROOT, "target", "debug", "fz")
failures = []


def run(*cmd):
    return subprocess.run(cmd, check=True, capture_output=True, text=True).stdout


def check(label, ok, detail=""):
    print(f"  {'OK  ' if ok else 'FAIL'} {label} {detail}")
    if not ok:
        failures.append(label)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def read(path):
    with open(path, "rb") as f:
        return f.read()


def write(path, data):
    with open(path, "wb") as f:
        f.write(data)


class Mounted:
    def __init__(self, image, point, *options):
        self.image, self.point, self.options = image, point, options

    def __enter__(self):
        os.makedirs(self.point, exist_ok=True)
        cmd = ["ntfs-3g", "-o", ",".join(("no_detach",) + self.options), self.image, self.point]
        self.proc = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        for _ in range(100):
            if os.path.ismount(self.point):
                return self.point
            time.sleep(0.05)
        raise RuntimeError("mount thất bại")

    def __exit__(self, *exc):
        run("umount", self.point)
        self.proc.wait(timeout=30)


def recover(image, work, command, label):
    out = os.path.join(work, "out-" + label)
    before = sha(read(image))
    run(FZ, command, image, "--output", out)
    check("nguồn không bị thay đổi", before == sha(read(image)))
    with open(os.path.join(out, "fz-report.csv"), encoding="utf-8-sig", newline="") as f:
        return {r["original_path"]: r for r in csv.DictReader(f)}


def got(rows, path, digest):
    row = rows.get(path)
    return bool(row) and row["sha256"] == digest and sha(read(row["written_to"])) == digest


def main():
    random.seed(11)
    work = tempfile.mkdtemp()
    try:
        image, point = os.path.join(work, "f.img"), os.path.join(work, "mnt")
        with open(image, "wb") as f:
            f.truncate(64 << 20)
        run("mkntfs", "-F", "-q", "-c", "4096", image)
        words = [b"du", b"lieu", b"khoi", b"phuc", b"tai", b"lieu", b"\n"]
        stamp = 1_600_000_000
        files = {
            "nén\\văn bản.txt": b" ".join(random.choices(words, k=60_000)),
            "nén\\lặp lại.bin": b"ABCDEFGH" * 50_000,
            "nén\\ngẫu nhiên.bin": random.randbytes(150_000),
            "nén\\lẫn lộn.bin": (b"\0" * 100_000 + random.randbytes(70_000) + b"xyz " * 40_000),
        }
        with Mounted(image, point, "compression") as m:
            os.makedirs(os.path.join(m, "nén"))
            # Bật cờ FILE_ATTRIBUTE_COMPRESSED cho thư mục (big-endian 0x800).
            os.setxattr(os.path.join(m, "nén"), "system.ntfs_attrib_be", (0x800).to_bytes(4, "big"))
            for name, data in files.items():
                path = os.path.join(m, name.replace("\\", "/"))
                write(path, data)
                os.utime(path, (stamp, stamp))
        with Mounted(image, point) as m:
            # Lấp đầy volume rồi xóa xen kẽ để một file lớn bị chia hàng trăm mảnh.
            fillers = []
            try:
                for i in range(20000):
                    p = os.path.join(m, f"f{i}")
                    write(p, random.randbytes(4096))
                    fillers.append(p)
            except OSError:
                pass
            for p in fillers[1::2][:900]:
                os.remove(p)
            big = random.randbytes(3 << 20)
            files["mảnh.bin"] = big
            write(os.path.join(m, "mảnh.bin"), big)
            os.utime(os.path.join(m, "mảnh.bin"), (stamp, stamp))
        info = run("ntfsinfo", "-f", "-v", "-F", "nén/văn bản.txt", image)
        check("file thử thực sự được nén", "COMPRESSED" in info.upper())
        info = run("ntfsinfo", "-f", "-v", "-F", "mảnh.bin", image)
        check("file phân mảnh có $ATTRIBUTE_LIST", "$ATTRIBUTE_LIST" in info)

        print("File đang tồn tại (recover-volume)")
        rows = recover(image, work, "recover-volume", "live")
        for name, data in files.items():
            check(f"đúng SHA-256: {name}", got(rows, name, sha(data)))
        row = rows.get("mảnh.bin", {})
        check("giữ thời gian sửa đổi", row.get("modified_utc") == "2020-09-13T12:26:40Z"
              and int(os.path.getmtime(row["written_to"])) == stamp, row.get("modified_utc", ""))

        print("Sau khi xóa (recover-deleted)")
        with Mounted(image, point) as m:
            shutil.rmtree(os.path.join(m, "nén"))
            os.remove(os.path.join(m, "mảnh.bin"))
        rows = recover(image, work, "recover-deleted", "deleted")
        for name, data in files.items():
            check(f"đúng SHA-256: {name}", got(rows, name, sha(data)),
                  rows.get(name, {}).get("status", "không thấy"))
    finally:
        shutil.rmtree(work)
    print("KẾT QUẢ:", "ĐẠT" if not failures else f"LỖI {failures}")
    sys.exit(bool(failures))


main()
