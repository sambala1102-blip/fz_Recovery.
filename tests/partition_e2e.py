#!/usr/bin/env python3
"""Thử đầu-cuối xóa/tạo lại phân vùng trên ảnh đĩa GPT/MBR (sfdisk + mkntfs).

Thao tác phá được mô phỏng bằng cách ghi byte; chưa phải Partition Wizard thật.
"""
import hashlib, os, re, shutil, subprocess, sys, tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
FZ = os.path.join(ROOT, "target", "debug", "fz")
MB, SECTOR = 1 << 20, 512
failures = []


def check(label, ok, detail=""):
    print(f"  {'OK  ' if ok else 'FAIL'} {label} {detail}")
    if not ok:
        failures.append(label)


def sh(*cmd, **kw):
    return subprocess.run(cmd, check=True, capture_output=True, text=True, **kw).stdout


def sha(path):
    with open(path, "rb") as f:
        return hashlib.sha256(f.read()).hexdigest()


def make_volume(work, label, size_mb):
    path = os.path.join(work, label + ".vol")
    with open(path, "wb") as f:
        f.truncate(size_mb * MB)
    sh("mkntfs", "-F", "-q", "-c", "4096", "-L", label, path)
    content = os.urandom(100_000)
    src = os.path.join(work, "src")
    with open(src, "wb") as f:
        f.write(content)
    sh("ntfscp", "-f", path, src, f"dữ liệu {label}.bin")
    return path, hashlib.sha256(content).hexdigest()


def put(disk, offset, data):
    with open(disk, "r+b") as f:
        f.seek(offset)
        f.write(data)


def scan(disk):
    before = sha(disk)
    out = sh(FZ, "scan-partitions", disk)
    check("nguồn không bị thay đổi", before == sha(disk))
    table = [int(m) for m in re.findall(r"^  (?:GPT|MBR)[\w-]*\toffset=(\d+)", out, re.M)]
    found = []
    lines = out.splitlines()
    for i, line in enumerate(lines):
        m = re.match(r"  #\d+\toffset=(\d+)\tsize=(\d+)\tserial=(\w+)\t(\w+)\t(.*)", line)
        if m:
            use = lines[i + 1].split("dùng: ")[1].split() if i + 1 < len(lines) and "dùng:" in lines[i + 1] else []
            found.append(dict(start=int(m[1]), size=int(m[2]), level=m[4],
                              flags=m[5].split(","), use=use))
    return out, table, found


def file_in(disk, candidate, label, digest):
    """File gốc có đọc lại được đúng nội dung qua tham số mà fz gợi ý không."""
    work = tempfile.mkdtemp()
    img = os.path.join(work, "vol")
    try:
        opts = dict(zip(candidate["use"][::2], map(int, candidate["use"][1::2])))
        start = opts["--offset"]
        with open(disk, "rb") as f:
            f.seek(start)
            data = bytearray(f.read(candidate["size"]))
            f.seek(opts.get("--boot-at", start))
            data[:SECTOR] = f.read(SECTOR)
        # Đối chiếu bằng ntfs-3g trên bản sao, độc lập với fz.
        with open(img, "wb") as f:
            f.write(data)
        out = subprocess.run(["ntfscat", "-f", img, f"dữ liệu {label}.bin"], capture_output=True)
        # Và chính fz recover-volume phải ghi ra đúng nội dung đó.
        dest = os.path.join(work, "out")
        sh(FZ, "recover-volume", disk, "--output", dest, *candidate["use"])
        mine = [sha(os.path.join(d, n)) for d, _, ns in os.walk(dest) for n in ns
                if n == f"dữ liệu {label}.bin"]
        return hashlib.sha256(out.stdout).hexdigest() == digest and mine == [digest]
    finally:
        shutil.rmtree(work)


def main():
    work = tempfile.mkdtemp()
    try:
        a, ha = make_volume(work, "A", 40)
        b, hb = make_volume(work, "B", 24)
        disk = os.path.join(work, "disk.img")
        with open(disk, "wb") as f:
            f.truncate(80 * MB)
        layout = "label: gpt\nstart=2048, size=81920, type=EBD0A0A2-B9E5-4433-87C0-68B6B72699C7\n" \
                 "start=83968, size=49152, type=EBD0A0A2-B9E5-4433-87C0-68B6B72699C7\n"
        sh("sfdisk", "-q", disk, input=layout)
        a_at, b_at = 2048 * SECTOR, 83968 * SECTOR
        put(disk, a_at, open(a, "rb").read())
        put(disk, b_at, open(b, "rb").read())
        both = {a_at, b_at}
        confirmed = lambda found: {c["start"] for c in found if c["level"] == "Confirmed"}
        by = lambda found, at, size: next(c for c in found if c["start"] == at and c["size"] == size)

        print("Đĩa còn nguyên")
        _, table, found = scan(disk)
        check("đọc đúng GPT", set(table) == both, str(table))
        check("thấy đúng hai volume", confirmed(found) == both and len(found) == 2, str(found))

        print("GPT chính hỏng, còn GPT backup")
        d = os.path.join(work, "gpt.img")
        shutil.copy(disk, d)
        put(d, SECTOR, bytes(SECTOR))
        out, table, _ = scan(d)
        check("dùng GPT backup", set(table) == both and "GPT-backup" in out)

        print("Xóa cả hai phân vùng (mất MBR và hai bản GPT)")
        d = os.path.join(work, "gone.img")
        shutil.copy(disk, d)
        put(d, 0, bytes(34 * SECTOR))
        put(d, 80 * MB - 33 * SECTOR, bytes(33 * SECTOR))
        _, table, found = scan(d)
        check("bảng trống", table == [])
        check("tìm lại hai volume", confirmed(found) == both, str(found))
        for at, size, label, digest in ((a_at, 40, "A", ha), (b_at, 24, "B", hb)):
            check(f"đọc lại file của {label}", file_in(d, by(found, at, size * MB), label, digest))

        print("Thêm: boot sector chính của A bị hỏng")
        put(d, a_at, bytes(SECTOR))
        _, _, found = scan(d)
        c = by(found, a_at, 40 * MB)
        check("tìm được qua backup boot", "--boot-at" in c["use"] and c["level"] == "Confirmed", str(c))
        check("đọc lại file của A", file_in(d, c, "A", ha))

        print("Xóa phân vùng A rồi tạo volume nhỏ hơn cùng vị trí")
        d = os.path.join(work, "new.img")
        shutil.copy(disk, d)
        n, hn = make_volume(work, "N", 8)
        put(d, a_at, open(n, "rb").read())
        _, _, found = scan(d)
        versions = [c for c in found if c["start"] == a_at]
        check("hai phiên bản tại cùng offset", sorted(c["size"] for c in versions) == [8 * MB, 40 * MB],
              str(versions))
        old = by(found, a_at, 40 * MB)
        print(f"    volume cũ: {old['level']} {old['flags']}")
        check("MFT của volume mới không bị gán cho volume cũ",
              old["level"] == "MirrorOnly" and "MFT" not in old["flags"], str(old))
        r = subprocess.run([FZ, "scan-volume", d, *old["use"]], capture_output=True, text=True)
        check("từ chối đọc volume cũ bằng MFT của volume mới",
              r.returncode == 1 and "filesystem khác" in r.stderr, r.stderr.strip()[-120:])
        check("file của volume mới đọc đúng", file_in(d, by(found, a_at, 8 * MB), "N", hn))

        print("MBR")
        d = os.path.join(work, "mbr.img")
        with open(d, "wb") as f:
            f.truncate(48 * MB)
        sh("sfdisk", "-q", d, input="label: dos\nstart=2048, size=81920, type=7\n")
        put(d, a_at, open(a, "rb").read())
        _, table, found = scan(d)
        check("đọc đúng MBR", table == [a_at] and confirmed(found) == {a_at}, str((table, found)))
    finally:
        shutil.rmtree(work)
    print("KẾT QUẢ:", "ĐẠT" if not failures else f"LỖI {failures}")
    sys.exit(bool(failures))


main()
