#!/usr/bin/env python3
"""Format nhầm: `mkntfs -Q` thật đè lên volume có dữ liệu (mkntfs + ntfs-3g).

Chưa phải Quick Format của Windows. Kịch bản "MFT cũ mất nhiều hơn" xóa trắng record thủ công.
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


def build(work, cluster):
    image, point = os.path.join(work, f"base{cluster}.img"), os.path.join(work, "mnt")
    with open(image, "wb") as f:
        f.truncate(96 << 20)
    run("mkntfs", "-F", "-q", "-c", str(cluster), image)
    truth = {}
    with Mounted(image, point) as m:
        for folder, count in (("Ảnh gia đình\\Tết 2026", 8), ("Kế toán\\Sổ sách", 6), ("Nhiều file", 150)):
            os.makedirs(os.path.join(m, folder.replace("\\", "/")))
            for i in range(count):
                size = 100 if folder == "Nhiều file" else 40_000 + i * 7_000
                name = f"{folder}\\tệp {i:03d}.dat"
                data = os.urandom(size)
                write(os.path.join(m, name.replace("\\", "/")), data)
                truth[name] = sha(data)
    return image, truth


def recover(image, work, label):
    out = os.path.join(work, "out-" + label)
    before = sha(read(image))
    log = run(FZ, "recover-remnants", image, "--output", out)
    check("nguồn không bị thay đổi", before == sha(read(image)))
    files = {}
    for base, _, names in os.walk(out):
        for n in names:
            if n == "fz-report.csv":
                continue
            path = os.path.join(base, n)
            fs, bucket, *rel = os.path.relpath(path, out).split(os.sep)
            files[(fs, bucket, "\\".join(rel))] = sha(read(path))
    return log, files


def report(truth, files):
    exact = {p for (_, _, p), h in files.items() if truth.get(p) == h}
    content = set(files.values()) & set(truth.values())
    wrong = [p for (_, b, p), h in files.items() if b == "complete" and h not in truth.values()]
    check("không có file sai nội dung trong complete/", not wrong, str(wrong[:3]))
    check("chỉ một filesystem cũ", len({k[0] for k in files}) <= 1)
    print(f"  đúng đường dẫn + SHA-256: {len(exact)}/{len(truth)}; đúng nội dung: {len(content)}/{len(truth)}")
    total = [b for _, b, _ in files]
    bad = [b for (_, b, _), h in files.items() if h not in truth.values()]
    print("  theo mức: " + ", ".join(
        f"{k}={total.count(k)} (sai nội dung {bad.count(k)})" for k in sorted(set(total))))
    return exact


def names_from_index(work):
    """Record của thư mục con mất, nhưng INDX của thư mục cha còn: phải lấy lại được tên."""
    image, point = os.path.join(work, "idx.img"), os.path.join(work, "mnt")
    with open(image, "wb") as f:
        f.truncate(96 << 20)
    run("mkntfs", "-F", "-q", "-c", "4096", image)
    truth, lost = {}, []
    with Mounted(image, point) as m:
        for i in range(60):
            folder = os.path.join(m, "Dự án", f"Khách hàng số {i:02d}")
            os.makedirs(folder)
            lost.append(os.stat(folder).st_ino)
            data = os.urandom(3000)
            write(os.path.join(folder, "báo giá.dat"), data)
            truth[f"Dự án\\Khách hàng số {i:02d}\\báo giá.dat"] = sha(data)
    run("mkntfs", "-F", "-Q", "-q", "-c", "4096", image)
    data = bytearray(read(image))
    for at in range(0, len(data), 1024):
        if data[at:at + 4] == b"FILE" and int.from_bytes(data[at + 0x2C:at + 0x30], "little") in lost:
            data[at:at + 1024] = bytes(1024)
    write(image, bytes(data))
    _, files = recover(image, work, "idx")
    exact = report(truth, files)
    check("lấy lại được tên thư mục từ INDX", len(exact) * 10 >= len(truth) * 8)


def main():
    work = tempfile.mkdtemp()
    try:
        for cluster in (4096, 1024):
            base, truth = build(work, cluster)
            print(f"Quick format cùng vị trí, cùng kích thước, cluster {cluster}")
            image = os.path.join(work, f"fmt{cluster}.img")
            shutil.copy(base, image)
            run("mkntfs", "-F", "-Q", "-q", "-c", str(cluster), image)
            log, files = recover(image, work, f"fmt{cluster}")
            exact = report(truth, files)
            check("khôi phục đúng ít nhất 90% file", len(exact) * 10 >= len(truth) * 9)
            check("hình học được kiểm bằng INDX", "đã kiểm bằng INDX" in log)

        print("Format rồi ghi thêm 20 MiB dữ liệu mới")
        base, truth = build(work, 4096)
        image = os.path.join(work, "used.img")
        shutil.copy(base, image)
        run("mkntfs", "-F", "-Q", "-q", "-c", "4096", image)
        new = {}
        with Mounted(image, os.path.join(work, "mnt")) as m:
            for i in range(20):
                data = os.urandom(1 << 20)
                write(os.path.join(m, f"mới {i}.bin"), data)
                new[f"mới {i}.bin"] = sha(data)
        log, files = recover(image, work, "used")
        report(truth, files)
        check("không lẫn file của filesystem mới", not any(p in new for _, _, p in files)
              and "mới " not in log)

        print("MFT cũ mất 128 record đầu (mất record của các thư mục)")
        image = os.path.join(work, "cut.img")
        shutil.copy(base, image)
        run("mkntfs", "-F", "-Q", "-q", "-c", "4096", image)
        data = bytearray(read(image))
        hit = 0
        for at in range(0, len(data), 1024):
            if data[at:at + 4] == b"FILE" and 28 <= int.from_bytes(data[at + 0x2C:at + 0x30], "little") < 128:
                data[at:at + 1024] = bytes(1024)
                hit += 1
        write(image, bytes(data))
        print(f"  đã xóa trắng {hit} record")
        log, files = recover(image, work, "cut")
        report(truth, files)
        listed = [line.split("\t")[2].rsplit("\\", 1)[-1]
                  for line in log.splitlines() if line.startswith("MetadataOnly")]
        print(f"  chỉ còn tên: {len(listed)} mục")
        check("file mất record vẫn được kể tên", len(listed) >= 30)
        orphans = sum(p.startswith("$Orphan") for _, _, p in files)
        print(f"  file đặt dưới $Orphan: {orphans}")
        for folder in ("Nhiều file", "Ảnh gia đình", "Kế toán"):
            print(f"  tên '{folder}' còn trên đĩa: {folder.encode('utf-16-le') in data}")

        print("Mất record thư mục con, INDX thư mục cha còn")
        names_from_index(work)
    finally:
        shutil.rmtree(work)
    print("KẾT QUẢ:", "ĐẠT" if not failures else f"LỖI {failures}")
    sys.exit(bool(failures))


main()
