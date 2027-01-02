#!/usr/bin/env python3
"""Nghiệm thu quy tắc trạng thái (G0) trên NTFS thật (mkntfs + ntfs-3g, cần root và FUSE).

Xoá được MÔ PHỎNG bằng cách tắt cờ in-use và trả cluster. "Cấp phát lại" là bật bit
$Bitmap; "ghi đè" là đổi byte thật trong cluster.
"""
import csv, hashlib, io, os, re, shutil, struct, subprocess, sys, tempfile, time, zipfile, zlib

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


def offset(runs, pos):
    for vcn, lcn, length in runs:
        if vcn * 4096 <= pos < (vcn + length) * 4096:
            return lcn * 4096 + pos - vcn * 4096
    raise ValueError(pos)


def set_bits(image, clusters, value):
    bitmap = runs_of(image, 6)
    with open(image, "r+b") as f:
        for c in clusters:
            at = offset(bitmap, c // 8)
            f.seek(at)
            byte = f.read(1)[0]
            f.seek(at)
            f.write(bytes([byte | 1 << c % 8 if value else byte & ~(1 << c % 8)]))


def delete(image, record):
    """Tắt in-use, tăng sequence, trả cluster; run list giữ nguyên như Windows."""
    mft = runs_of(image, 0)
    clusters = [c for _, lcn, n in runs_of(image, record) for c in range(lcn, lcn + n)]
    with open(image, "r+b") as f:
        base = offset(mft, record * 1024)
        f.seek(base + 0x10)
        seq = struct.unpack("<H", f.read(2))[0]
        f.seek(base + 0x10)
        f.write(struct.pack("<H", seq + 1))
        f.seek(base + 0x16)
        flags = struct.unpack("<H", f.read(2))[0]
        f.seek(base + 0x16)
        f.write(struct.pack("<H", flags & ~1))
    set_bits(image, clusters, False)
    return clusters


def png(size):
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 64, 64, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", os.urandom(size)) + chunk(b"IEND", b""))


def docx():
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w", zipfile.ZIP_DEFLATED) as z:
        z.writestr("word/a.xml", os.urandom(3000) + b"a" * 20000)
        z.writestr("word/b.xml", os.urandom(9000))
    return buffer.getvalue()


def broken_directory():
    """CRC trong central directory sai: nội dung entry đúng nhưng file đã hỏng."""
    data = bytearray(docx())
    data[data.find(b"PK\x01\x02") + 16] ^= 0xFF
    return bytes(data)


FILES = {
    "tốt.docx": docx(),
    "hỏng mục lục.docx": broken_directory(),
    "nguyên.png": png(30_000),          # cấp phát lại nhưng byte còn nguyên
    "bị đè.png": png(30_000),           # bị ghi đè thật
    "trống.png": png(20_000),           # cluster trống, còn nguyên
    "cấp phát.txt": os.urandom(20_000), # cấp phát lại, không có checksum
    "bị đè.txt": os.urandom(20_000),    # ghi đè, không định dạng nào phát hiện được
    "nhỏ.txt": b"noi dung nho\n" * 5,   # resident
}


def main():
    work = tempfile.mkdtemp()
    try:
        image, point = os.path.join(work, "s.img"), os.path.join(work, "mnt")
        with open(image, "wb") as f:
            f.truncate(64 << 20)
        run("mkntfs", "-F", "-q", "-c", "4096", image)
        records = {}
        with Mounted(image, point) as m:
            for name, data in FILES.items():
                with open(os.path.join(m, name), "wb") as f:
                    f.write(data)
                records[name] = os.stat(os.path.join(m, name)).st_ino
        clusters = {n: delete(image, r) for n, r in records.items()}
        set_bits(image, clusters["nguyên.png"] + clusters["cấp phát.txt"], True)
        for name in ("bị đè.png", "bị đè.txt"):
            with open(image, "r+b") as f:
                f.seek(clusters[name][2] * 4096)
                f.write(os.urandom(4096))
            set_bits(image, clusters[name], True)
        out = os.path.join(work, "out")
        before = sha(read(image))
        run(FZ, "recover-deleted", image, "--output", out)
        check("nguồn không bị thay đổi", before == sha(read(image)))
        with open(os.path.join(out, "fz-report.csv"), encoding="utf-8-sig", newline="") as f:
            rows = {r["original_path"]: r for r in csv.DictReader(f)}

        def expect(name, status, same):
            row = rows.get(name)
            if row is None:
                check(f"{name}: có trong báo cáo", False)
                return
            written = row["written_to"]
            exact = bool(written) and sha(read(written)) == sha(FILES[name])
            folder = os.path.relpath(written, out).split(os.sep)[0] if written else "-"
            check(f"{name}: {status}", row["status"] == status and folder == status.lower(),
                  f"(thực tế {row['status']}, thư mục {folder})")
            check(f"{name}: {'đúng SHA-256' if same else 'nội dung khác bản gốc'}",
                  bool(written) and exact == same)

        expect("nguyên.png", "Complete", True)
        expect("trống.png", "Complete", True)
        expect("nhỏ.txt", "Complete", True)
        expect("tốt.docx", "Complete", True)
        # File "gốc" đã hỏng mục lục: đọc đúng byte nhưng không được xác nhận.
        expect("hỏng mục lục.docx", "Unverified", True)
        expect("cấp phát.txt", "Unverified", True)
        expect("bị đè.png", "Corrupted", False)
        # Giới hạn phải nói thật: không có checksum thì không phát hiện được ghi đè.
        expect("bị đè.txt", "Unverified", False)
        wrong = [n for n, r in rows.items()
                 if r["status"] == "Complete" and n in FILES and sha(read(r["written_to"])) != sha(FILES[n])]
        check("không có file sai nội dung mang nhãn Complete", not wrong, str(wrong))
    finally:
        shutil.rmtree(work)
    print("KẾT QUẢ:", "ĐẠT" if not failures else f"LỖI {failures}")
    sys.exit(bool(failures))


main()
