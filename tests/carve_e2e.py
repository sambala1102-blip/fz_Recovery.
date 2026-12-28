#!/usr/bin/env python3
"""Carving và báo cáo: đối chiếu SHA-256 với file gốc (cần Pillow cho PNG/JPEG)."""
import csv, hashlib, io, os, random, shutil, subprocess, sys, tempfile, zipfile
from PIL import Image

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
FZ = os.path.join(ROOT, "target", "debug", "fz")
failures = []


def check(label, ok, detail=""):
    print(f"  {'OK  ' if ok else 'FAIL'} {label} {detail}")
    if not ok:
        failures.append(label)


def run(*cmd):
    return subprocess.run(cmd, check=True, capture_output=True, text=True).stdout


def sha(data):
    return hashlib.sha256(data).hexdigest()


def write(path, data):
    with open(path, "wb") as f:
        f.write(data)


def read(path):
    with open(path, "rb") as f:
        return f.read()


def picture(fmt, **kw):
    img = Image.frombytes("RGB", (300, 200), random.randbytes(300 * 200 * 3))
    out = io.BytesIO()
    img.save(out, fmt, **kw)
    return out.getvalue()


class Unseekable(io.RawIOBase):
    """Buộc zipfile dùng data descriptor, như nhiều trình ghi theo luồng."""

    def __init__(self):
        self.data = bytearray()

    def writable(self):
        return True

    def write(self, b):
        self.data += b
        return len(b)


def archive(names, method, streamed=False):
    out = Unseekable() if streamed else io.BytesIO()
    with zipfile.ZipFile(out, "w", method) as z:
        for i, name in enumerate(names):
            with z.open(name, "w") as f:
                f.write(("dòng dữ liệu %d\n" % i).encode() * 3000 + random.randbytes(5000))
    return bytes(out.data) if streamed else out.getvalue()


def pdf():
    body = b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog >>\nendobj\n" + b"% " + b"x" * 9000 + b"\n"
    xref = len(body)
    return body + b"xref\n0 1\n0000000000 65535 f \ntrailer\n<< /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % xref


def video(work, name, *extra):
    path = os.path.join(work, name)
    run("ffmpeg", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc=duration=2:size=320x240:rate=25",
        "-c:v", "mpeg4", *extra, path)
    return read(path)


def carve(image, work, label, *extra):
    out = os.path.join(work, "out-" + label)
    before = sha(read(image))
    run(FZ, "carve", image, "--output", out, *extra)
    check("nguồn không bị thay đổi", before == sha(read(image)))
    found = {}
    for base, _, names in os.walk(out):
        for n in names:
            if n != "fz-report.csv":
                found[sha(read(os.path.join(base, n)))] = (os.path.basename(base), n)
    return out, found


def check_report(out):
    with open(os.path.join(out, "fz-report.csv"), encoding="utf-8-sig", newline="") as f:
        rows = list(csv.DictReader(f))
    written = [r for r in rows if r["written_to"]]
    ok = all(sha(read(r["written_to"])) == r["sha256"] and
             os.path.getsize(r["written_to"]) == int(r["size"]) for r in written)
    check("SHA-256 trong báo cáo khớp file đã ghi", ok and bool(written), f"({len(written)} file)")
    return rows


def main():
    random.seed(7)
    work = tempfile.mkdtemp()
    try:
        files = {
            "png": picture("PNG"),
            "jpg": picture("JPEG", quality=92),
            "jpg lũy tiến": picture("JPEG", progressive=True),
            "docx": archive(["[Content_Types].xml", "word/document.xml"], zipfile.ZIP_DEFLATED),
            "xlsx luồng": archive(["[Content_Types].xml", "xl/workbook.xml"], zipfile.ZIP_DEFLATED, True),
            "zip stored": archive(["a.txt", "b.txt"], zipfile.ZIP_STORED),
            "pdf": pdf(),
            "mp4": video(work, "a.mp4"),
            "mp4 faststart": video(work, "b.mp4", "-movflags", "+faststart"),
            "mov": video(work, "c.mov"),
        }
        image = bytearray(random.randbytes(512))
        for data in files.values():
            image += bytes(-len(image) % 4096) + data + bytes(8192)
        # File hỏng và chữ ký giả không được xuất ra.
        broken_png, broken_zip = bytearray(files["png"]), bytearray(files["docx"])
        broken_png[len(broken_png) // 2] ^= 1
        broken_zip[200] ^= 1
        for junk in (bytes(broken_png), bytes(broken_zip), b"\x89PNG\r\n\x1a\n" + random.randbytes(5000),
                     b"PK\x03\x04" + random.randbytes(5000), b"\xff\xd8\xff" + random.randbytes(5000)):
            image += bytes(-len(image) % 4096) + junk
        # Một file ở sát cuối image.
        tail = archive(["cuối.txt"], zipfile.ZIP_DEFLATED, True)
        image += bytes(-len(image) % 4096) + tail
        files["zip cuối image"] = tail
        path = os.path.join(work, "raw.img")
        write(path, bytes(image))

        print("Carving file liền mạch, kèm dữ liệu hỏng và chữ ký giả")
        out, found = carve(path, work, "raw")
        for label, data in files.items():
            got = found.get(sha(data))
            check(f"đúng SHA-256: {label}", got is not None, str(got[0]) if got else "")
        extra = [v for k, v in found.items() if k not in {sha(d) for d in files.values()}]
        check("không có kết quả sai", not extra, str(extra))
        check_report(out)

        print("PNG bị tách hai mảnh bởi dữ liệu lạ")
        png = files["png"]
        for cluster, cut, gap in ((4096, 5, 3), (4096, 30, 200)):
            data = bytearray(4096) + png[:cut * cluster] + random.randbytes(gap * cluster) + png[cut * cluster:]
            data += bytes(8192)
            path = os.path.join(work, f"frag{gap}.img")
            write(path, bytes(data))
            _, found = carve(path, work, f"frag{gap}")
            check(f"ghép đúng khi hở {gap} cluster", sha(png) in found)

        print("Trên volume NTFS: chỉ quét cluster trống")
        vol = os.path.join(work, "vol.img")
        with open(vol, "wb") as f:
            f.truncate(48 << 20)
        run("mkntfs", "-F", "-q", "-c", "4096", vol)
        src = os.path.join(work, "src")
        write(src, files["jpg"])
        run("ntfscp", "-f", vol, src, "còn.jpg")
        data = bytearray(read(vol))
        data[40 << 20:(40 << 20) + len(files["docx"])] = files["docx"]
        write(vol, bytes(data))
        _, everything = carve(vol, work, "all")
        _, free = carve(vol, work, "free", "--free-only")
        check("quét toàn bộ thấy cả hai", {sha(files["jpg"]), sha(files["docx"])} <= set(everything))
        check("--free-only bỏ file đang tồn tại", sha(files["jpg"]) not in free and sha(files["docx"]) in free)

        print("Báo cáo của recover-volume")
        out = os.path.join(work, "out-volume")
        run(FZ, "recover-volume", vol, "--output", out)
        rows = check_report(out)
        got = [r for r in rows if r["original_path"] == "còn.jpg"]
        check("báo cáo có file gốc với đúng hash", bool(got) and got[0]["sha256"] == sha(files["jpg"]))
    finally:
        shutil.rmtree(work)
    print("KẾT QUẢ:", "ĐẠT" if not failures else f"LỖI {failures}")
    sys.exit(bool(failures))


main()
