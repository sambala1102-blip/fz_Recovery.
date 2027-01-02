#!/usr/bin/env python3
"""Thử đầu-cuối Recycle Bin trên NTFS thật (mkntfs + ntfs-3g, cần root và FUSE).

Cấu trúc $Recycle.Bin do script dựng, không phải do Windows Explorer tạo.
Kịch bản "Empty Recycle Bin" được MÔ PHỎNG bằng cách vá record và $Bitmap.
"""
import hashlib, os, re, shutil, struct, subprocess, sys, tempfile, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
FZ = os.path.join(ROOT, "target", "debug", "fz")
SID = "S-1-5-21-1111-2222-3333-1001"
failures = []


def run(*cmd):
    return subprocess.run(cmd, check=True, capture_output=True, text=True).stdout


def check(label, ok, detail=""):
    print(f"  {'OK  ' if ok else 'FAIL'} {label} {detail}")
    if not ok:
        failures.append(label)


def digest(path):
    with open(path, "rb") as f:
        return hashlib.sha256(f.read()).hexdigest()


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


def write(path, data):
    with open(path, "wb") as f:
        f.write(data)


def index_v2(size, original):
    text = (original + "\0").encode("utf-16-le")
    return struct.pack("<QQQI", 2, size, 134_000_000_000_000_000, len(text) // 2) + text


def runs_of(image, record):
    """[(vcn, lcn, len)] của $DATA theo ntfsinfo (độc lập với fz)."""
    out, data, found = run("ntfsinfo", "-f", "-v", "-i", str(record), image), False, []
    for line in out.splitlines():
        if line.startswith("Dumping attribute"):
            data = "(0x80)" in line
        m = re.match(r"\s+(0x[0-9a-f]+)\s+(0x[0-9a-f]+)\s+(0x[0-9a-f]+)\s*$", line)
        if data and m:
            found.append(tuple(int(x, 16) for x in m.groups()))
    return found


def build(work):
    image, point = os.path.join(work, "bin.img"), os.path.join(work, "mnt")
    with open(image, "wb") as f:
        f.truncate(64 << 20)
    run("mkntfs", "-F", "-q", "-c", "4096", image)
    truth, records = {}, {}
    with Mounted(image, point) as m:
        docs = os.path.join(m, "Users", "Tài liệu", "Dự án 2026")
        os.makedirs(docs)
        binned = os.path.join(m, "$Recycle.Bin", SID)
        os.makedirs(binned)

        # Lấp đầy volume rồi xóa xen kẽ để file lớn bị phân mảnh.
        fillers = []
        try:
            for i in range(2000):
                p = os.path.join(m, f"filler{i}")
                write(p, os.urandom(64 * 1024))
                fillers.append(p)
        except OSError:
            pass
        for p in fillers[::2]:
            os.remove(p)

        files = {
            "báo cáo quý 4.docx": os.urandom(50_000),
            "ghi chú nhỏ.txt": "xin chào\n".encode() * 8,
            "tên rất dài " + "abcdefghij" * 18 + ".bin": os.urandom(9_000),
            "video phân mảnh.mp4": os.urandom(3 << 20),
            "bị ghi đè.dat": os.urandom(20_000),
            "chỉ còn I.dat": os.urandom(5_000),
            "chỉ còn R.dat": os.urandom(6_000),
        }
        for n, (name, data) in enumerate(files.items()):
            source = os.path.join(docs, name)
            write(source, data)
            ext = os.path.splitext(name)[1]
            suffix = f"AB{n:04d}{ext}"
            original = "C:\\Users\\Tài liệu\\Dự án 2026\\" + name
            os.rename(source, os.path.join(binned, "$R" + suffix))
            write(os.path.join(binned, "$I" + suffix), index_v2(len(data), original))
            truth[original] = hashlib.sha256(data).hexdigest()
            records[name] = [os.stat(os.path.join(binned, p + suffix)).st_ino for p in ("$I", "$R")]
        folder = os.path.join(binned, "$RZZ0001")
        os.makedirs(os.path.join(folder, "ảnh nhỏ"))
        total = 0
        ids = []
        for rel, size in (("a.jpg", 30_000), ("ảnh nhỏ/b.txt", 100)):
            data = os.urandom(size)
            write(os.path.join(folder, rel), data)
            truth["C:\\Users\\Ảnh cũ\\" + rel.replace("/", "\\")] = hashlib.sha256(data).hexdigest()
            ids.append(os.stat(os.path.join(folder, rel)).st_ino)
            total += size
        write(os.path.join(binned, "$IZZ0001"), index_v2(total, "C:\\Users\\Ảnh cũ"))
        ids += [os.stat(os.path.join(binned, "$IZZ0001")).st_ino,
                os.stat(os.path.join(folder, "ảnh nhỏ")).st_ino, os.stat(folder).st_ino]
        records["folder"] = ids
        write(os.path.join(m, "không xóa.txt"), b"live")
    return image, truth, records


def record_offset(mft, record):
    pos = record * 1024
    for vcn, lcn, length in mft:
        if vcn * 4096 <= pos < (vcn + length) * 4096:
            return lcn * 4096 + pos - vcn * 4096
    raise ValueError(record)


def wipe_records(image, records):
    """Mô phỏng record đã bị dùng lại: không còn gì đọc được."""
    mft = runs_of(image, 0)
    with open(image, "r+b") as f:
        for record in records:
            f.seek(record_offset(mft, record))
            f.write(bytes(1024))


def simulate_empty(image, records, keep_allocated):
    """Như Windows đánh dấu xóa: tắt in-use, tăng sequence, trả cluster."""
    mft, bitmap = runs_of(image, 0), runs_of(image, 6)

    def offset(runs, pos):
        for vcn, lcn, length in runs:
            if vcn * 4096 <= pos < (vcn + length) * 4096:
                return lcn * 4096 + pos - vcn * 4096
        raise ValueError(pos)

    freed = []
    for record in records:
        if record != keep_allocated:
            freed += [c for _, lcn, n in runs_of(image, record) for c in range(lcn, lcn + n)]
    with open(image, "r+b") as f:
        for record in records:
            base = offset(mft, record * 1024)
            f.seek(base + 0x10)
            seq = struct.unpack("<H", f.read(2))[0]
            f.seek(base + 0x10)
            f.write(struct.pack("<H", seq + 1))
            f.seek(base + 0x16)
            flags = struct.unpack("<H", f.read(2))[0]
            f.seek(base + 0x16)
            f.write(struct.pack("<H", flags & ~1))
        for cluster in freed:
            at = offset(bitmap, cluster // 8)
            f.seek(at)
            byte = f.read(1)[0]
            f.seek(at)
            f.write(bytes([byte & ~(1 << (cluster % 8))]))


def recover(image, work, label):
    out = os.path.join(work, "out-" + label)
    before = digest(image)
    log = run(FZ, "recover-recycle", image, "--output", out)
    check("nguồn không bị thay đổi", before == digest(image))
    rows = [l.split("\t") for l in log.splitlines() if l.count("\t") == 3]
    files = {}
    for base, _, names in os.walk(out):
        for n in names:
            path = os.path.join(base, n)
            bucket, _, rel = os.path.relpath(path, out).partition(os.sep)
            files[(bucket, rel)] = digest(path)
    return rows, files


def as_rel(original):
    return original.replace("C:\\", "C_/").replace("\\", "/")


def score(truth, files):
    exact = {o for o, h in truth.items() for (b, rel), got in files.items()
             if rel == as_rel(o) and got == h}
    wrong_complete = [rel for (b, rel), got in files.items()
                      if b == "complete" and got not in truth.values()]
    check("không có file sai nội dung trong complete/", not wrong_complete, str(wrong_complete))
    print(f"  đúng đường dẫn + SHA-256: {len(exact)}/{len(truth)}")
    return exact


def main():
    work = tempfile.mkdtemp()
    try:
        image, truth, records = build(work)
        big = records["video phân mảnh.mp4"][1]
        print(f"file lớn có {len(runs_of(image, big))} run")
        check("file lớn thực sự phân mảnh", len(runs_of(image, big)) > 1)
        full = lambda n: "C:\\Users\\Tài liệu\\Dự án 2026\\" + n
        only_i, only_r = full("chỉ còn I.dat"), full("chỉ còn R.dat")

        print("Xóa riêng $I, record còn nguyên")
        partial = os.path.join(work, "partial.img")
        shutil.copy(image, partial)
        with Mounted(partial, os.path.join(work, "mnt")) as m:
            os.remove(os.path.join(m, "$Recycle.Bin", SID, "$IAB0006.dat"))
        rows, files = recover(partial, work, "partial")
        check("vẫn ghép được từ $I đã xóa",
              any(r[2] == only_r and r[3] == "$I lấy từ record đã xóa" for r in rows))
        score(truth, files)

        pristine = os.path.join(work, "pristine.img")
        shutil.copy(image, pristine)

        # Từ đây: $R của một file và $I của file khác mất hẳn.
        wipe_records(image, [records["chỉ còn I.dat"][1], records["chỉ còn R.dat"][0]])

        print("A1: còn trong Recycle Bin")
        rows, files = recover(image, work, "live")
        exact = score(truth, files)
        for missing in set(truth) - exact:
            print("   thiếu:", missing[-60:], [r[0] + " " + r[3] for r in rows if r[2] == missing])
        check("khôi phục đủ trừ mục thiếu $I/$R", exact == set(truth) - {only_i, only_r})
        status = {r[2]: r[0] for r in rows}
        check("$I không có $R là MetadataOnly", status.get(only_i) == "MetadataOnly")
        orphan = [h for (b, _), h in files.items() if b == "content_only"]
        check("$R không có $I vẫn lấy được nội dung", truth[only_r] in orphan)
        check("file ngoài thùng rác không bị liệt kê", "không xóa" not in str(rows))

        print("A2: Empty Recycle Bin (mô phỏng)")
        emptied = os.path.join(work, "emptied.img")
        shutil.copy(image, emptied)
        gone = {records["chỉ còn I.dat"][1], records["chỉ còn R.dat"][0]}
        everything = [r for ids in records.values() for r in ids if r not in gone]
        lost = records["bị ghi đè.dat"][1]
        simulate_empty(emptied, everything, keep_allocated=lost)
        rows, files = recover(emptied, work, "emptied")
        exact = score(truth, files)
        status = {r[2]: r[0] for r in rows}
        overwritten = full("bị ghi đè.dat")
        # Chỉ bật bit $Bitmap, byte còn nguyên: cấp phát lại không phải bằng chứng ghi đè.
        check("cluster bị cấp phát lại là Unverified", status.get(overwritten) == "Unverified")
        check("file đó vẫn được ghi ra đúng nội dung", overwritten in exact)
        check("khôi phục đủ phần còn lại", exact == set(truth) - {only_i, only_r})
        check("video đã xóa là Unverified", status.get(full("video phân mảnh.mp4")) == "Unverified")

        print("Xóa bằng ntfs-3g (chưa rõ có giống Windows, chỉ để quan sát)")
        removed = os.path.join(work, "removed.img")
        shutil.copy(pristine, removed)
        with Mounted(removed, os.path.join(work, "mnt")) as m:
            shutil.rmtree(os.path.join(m, "$Recycle.Bin", SID))
        rows, files = recover(removed, work, "removed")
        score(truth, files)
        for kind in sorted({(r[0], r[3]) for r in rows}):
            print(f"  {sum((r[0], r[3]) == kind for r in rows)} x {kind[0]}: {kind[1]}")
    finally:
        shutil.rmtree(work)
    print("KẾT QUẢ:", "ĐẠT" if not failures else f"LỖI {failures}")
    sys.exit(bool(failures))


main()
