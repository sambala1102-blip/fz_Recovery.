#!/usr/bin/env python3
"""Thử đầu-cuối file đã xóa và INDX trên NTFS thật (mkntfs + ntfs-3g).

Việc xóa do ntfs-3g thực hiện, không phải Windows.
"""
import hashlib, os, shutil, subprocess, sys, tempfile, time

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
    def __init__(self, image, point):
        self.image, self.point = image, point

    def __enter__(self):
        os.makedirs(self.point, exist_ok=True)
        self.proc = subprocess.Popen(["ntfs-3g", "-o", "no_detach", self.image, self.point],
                                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        for _ in range(100):
            if os.path.ismount(self.point):
                return self.point
            time.sleep(0.05)
        raise RuntimeError("mount thất bại")

    def __exit__(self, *exc):
        run("umount", self.point)
        self.proc.wait(timeout=30)


def scan(image, work, label):
    out = os.path.join(work, "out-" + label)
    before = sha(read(image))
    log = run(FZ, "recover-deleted", image, "--output", out)
    check("nguồn không bị thay đổi", before == sha(read(image)))
    rows = {l.split("\t")[2]: l.split("\t") for l in log.splitlines() if l.count("\t") == 3}
    files = {}
    for base, _, names in os.walk(out):
        for n in names:
            path = os.path.join(base, n)
            bucket, _, rel = os.path.relpath(path, out).partition(os.sep)
            files[rel.replace("/", "\\")] = (bucket, sha(read(path)))
    return rows, files


def main():
    work = tempfile.mkdtemp()
    try:
        image, point = os.path.join(work, "d.img"), os.path.join(work, "mnt")
        with open(image, "wb") as f:
            f.truncate(64 << 20)
        run("mkntfs", "-F", "-q", "-c", "4096", image)
        truth, keep = {}, []
        with Mounted(image, point) as m:
            deep = os.path.join(m, "Công việc", "Hợp đồng 2026", "bản nháp")
            big = os.path.join(m, "Nhiều file")
            os.makedirs(deep)
            os.makedirs(big)
            for rel, size in (("phụ lục.pdf", 200_000), ("nhỏ.txt", 20), ("ảnh.jpg", 70_000)):
                data = os.urandom(size)
                write(os.path.join(deep, rel), data)
                truth["Công việc\\Hợp đồng 2026\\bản nháp\\" + rel] = sha(data)
            for i in range(300):
                name = f"tài liệu số {i:03d}.txt"
                write(os.path.join(big, name), f"nội dung {i}".encode())
                keep.append(name)

        print("Xóa cả cây thư mục và một phần thư mục lớn")
        removed = os.path.join(work, "removed.img")
        shutil.copy(image, removed)
        gone = keep[::3]
        with Mounted(removed, point) as m:
            shutil.rmtree(os.path.join(m, "Công việc"))
            for name in gone:
                os.remove(os.path.join(m, "Nhiều file", name))
        for i, name in enumerate(keep):
            if name in gone:
                truth["Nhiều file\\" + name] = sha(f"nội dung {i}".encode())
        rows, files = scan(removed, work, "removed")
        exact = [p for p, h in truth.items() if files.get(p, ("", ""))[1] == h]
        print(f"  đúng đường dẫn + SHA-256: {len(exact)}/{len(truth)}")
        check("khôi phục đủ file đã xóa", len(exact) == len(truth),
              str(sorted(set(truth) - set(exact))[:5]))
        check("không liệt kê file còn tồn tại",
              not any("Nhiều file\\" + n in rows for n in keep if n not in gone))

        print("Record bị dùng lại, chỉ còn INDX")
        with Mounted(removed, point) as m:
            os.makedirs(os.path.join(m, "mới"))
            for i in range(400):
                write(os.path.join(m, "mới", f"z{i}"), os.urandom(3000))
        rows, files = scan(removed, work, "reused")
        ghosts = [p for p, r in rows.items() if r[0] == "MetadataOnly" and "index" in r[3]]
        recovered = [p for p, h in truth.items() if files.get(p, ("", ""))[1] == h]
        print(f"  còn khôi phục nội dung: {len(recovered)}/{len(truth)}; chỉ còn tên: {len(ghosts)}")
        check("có tên lấy từ INDX", bool(ghosts))
        check("mọi tên từ INDX là tên từng tồn tại", all(p in truth for p in ghosts), str(ghosts[:3]))
        wrong = [p for p, (b, h) in files.items() if b == "complete" and p in truth and truth[p] != h]
        check("không có file sai nội dung trong complete/", not wrong, str(wrong[:3]))
    finally:
        shutil.rmtree(work)
    print("KẾT QUẢ:", "ĐẠT" if not failures else f"LỖI {failures}")
    sys.exit(bool(failures))


main()
