"""Thí nghiệm quick format: với các file fz chưa lấy lại được, trên đĩa còn lại gì?

make <ổ> <danh-sach.json>                       tạo dữ liệu trên ổ thử
analyze <truoc> <sau> <danh-sach.json> <thu-muc-fz> <carve.txt>
"""
import hashlib
import io
import json
import mmap
import os
import random
import struct
import sys
import zipfile
import zlib


def png(rng, size):
    def chunk(kind, body):
        return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))
    width = 64
    rows = max(1, size // (width * 3 + 1))
    raw = b"".join(b"\0" + rng.randbytes(width * 3) for _ in range(rows))
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, rows, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b""))


def pdf(rng, size):
    body = rng.randbytes(size // 2).hex().encode()
    out = bytearray(b"%PDF-1.4\n")
    offsets = []
    for obj in (b"<< /Type /Catalog /Pages 2 0 R >>", b"<< /Type /Pages /Kids [] /Count 0 >>",
                b"<< /Length %d >>\nstream\n%s\nendstream" % (len(body), body)):
        offsets.append(len(out))
        out += b"%d 0 obj\n%s\nendobj\n" % (len(offsets), obj)
    xref = len(out)
    out += b"xref\n0 4\n0000000000 65535 f \n" + b"".join(b"%010d 00000 n \n" % o for o in offsets)
    out += b"trailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % xref
    return bytes(out)


def docx(rng, size):
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w", zipfile.ZIP_STORED) as z:
        z.writestr("[Content_Types].xml", "<Types/>")
        z.writestr("word/document.xml", rng.randbytes(size))
    return out.getvalue()


def txt(rng, size):
    words = ["báo cáo", "doanh thu", "hợp đồng", "khách hàng", "tháng", "dự án"]
    out = []
    while sum(len(w) + 1 for w in out) < size:
        out.append(rng.choice(words) + str(rng.randrange(10 ** 6)))
    return " ".join(out).encode()


KINDS = {"png": png, "pdf": pdf, "docx": docx, "txt": txt, "dat": lambda rng, size: rng.randbytes(size)}
ROOTS = ["Ảnh gia đình", "Hợp đồng", "Kế toán", "Dự án", "Tài liệu học", "Sao lưu"]


def make(drive, listing):
    rng = random.Random(7)
    files = {}

    def add(i):
        kind = list(KINDS)[i % len(KINDS)]
        name = f"{ROOTS[i * len(ROOTS) // 3400 % len(ROOTS)]}\\nhóm {i % 4}\\tệp {i:05d}.{kind}"
        size = rng.choice([300, 2000, 6000, 15000, 40000]) + rng.randrange(500)
        data = KINDS[kind](rng, size)
        path = os.path.join(drive, *name.split("\\"))
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "wb") as f:
            f.write(data)
        files[name] = {"size": len(data), "sha": hashlib.sha256(data).hexdigest(), "kind": kind}

    for i in range(3000):
        add(i)
    # Gây phân mảnh giống dùng thật: xoá rải rác rồi chép thêm.
    # File xoá trước format cũng có thể được cứu: giữ mã băm để đối chiếu.
    deleted = {}
    for name in list(files)[::9]:
        deleted[name] = files[name]["sha"]
        os.remove(os.path.join(drive, *name.split("\\")))
        del files[name]
    for i in range(3000, 3300):
        add(i)
    with open(listing, "w", encoding="utf-8") as f:
        json.dump(files, f, ensure_ascii=False)
    with open(listing + ".deleted", "w", encoding="utf-8") as f:
        json.dump(deleted, f, ensure_ascii=False)
    print(f"tạo {len(files)} file trong {len(ROOTS)} thư mục gốc")


def fixup(raw):
    r = bytearray(raw)
    usa, count = struct.unpack_from("<HH", r, 4)
    if not 2 <= count <= 9 or usa + 2 * count > len(r) or (count - 1) * 512 > len(r):
        return None
    for i in range(1, count):
        if r[i * 512 - 2:i * 512] != r[usa:usa + 2]:
            return None
        r[i * 512 - 2:i * 512] = r[usa + 2 * i:usa + 2 * i + 2]
    return r


def parse_record(r):
    """(tên, cha, runs [(lcn, số cluster)] hoặc None nếu resident)."""
    at = struct.unpack_from("<H", r, 20)[0]
    name, parent, runs = None, None, None
    while at + 24 <= len(r):
        kind, size = struct.unpack_from("<II", r, at)
        if kind == 0xFFFFFFFF or size < 24 or at + size > len(r):
            break
        if kind == 0x30 and r[at + 8] == 0:
            v = at + struct.unpack_from("<H", r, at + 20)[0]
            found = r[v + 66:v + 66 + 2 * r[v + 64]].decode("utf-16-le", "replace")
            if name is None or len(found) > len(name):
                name, parent = found, struct.unpack_from("<Q", r, v)[0] & 0xFFFFFFFFFFFF
        if kind == 0x80 and r[at + 9] == 0 and r[at + 8] == 1:
            pos, lcn, runs = at + struct.unpack_from("<H", r, at + 32)[0], 0, []
            while pos < at + size and r[pos]:
                n, m = r[pos] & 15, r[pos] >> 4
                length = int.from_bytes(r[pos + 1:pos + 1 + n], "little")
                if m:
                    lcn += int.from_bytes(r[pos + 1 + n:pos + 1 + n + m], "little", signed=True)
                    runs.append((lcn, length))
                pos += 1 + n + m
        at += size
    return name, parent, runs


def positions(img, needle):
    at = img.find(needle)
    while at >= 0:
        yield at
        at = img.find(needle, at + 2)


def name_positions(img, names):
    """{tên: [vị trí UTF-16]} trong một lượt quét theo phần đầu chung của các tên."""
    needles = {n.encode("utf-16-le"): n for n in names}
    found = {n: [] for n in names}
    if not needles:
        return found
    common = os.path.commonprefix(sorted(needles))
    sizes = sorted({len(n) for n in needles})
    for at in positions(img, common):
        for size in sizes:
            name = needles.get(img[at:at + size])
            if name is not None:
                found[name].append(at)
    return found


def analyze(before, after, listing, outdir, carved):
    with open(listing, encoding="utf-8") as f:
        files = {n.rsplit("\\", 1)[1]: dict(v, path=n) for n, v in json.load(f).items()}
    a, b = open(before, "rb"), open(after, "rb")
    pre = mmap.mmap(a.fileno(), 0, access=mmap.ACCESS_READ)
    post = mmap.mmap(b.fileno(), 0, access=mmap.ACCESS_READ)
    start = next(at for at in range(0, 4 << 20, 512) if pre[at + 3:at + 11] == b"NTFS    ")
    cluster = struct.unpack_from("<H", pre, start + 11)[0] * pre[start + 13]

    # Sự thật trước format: record, run của từng file.
    for at in range(start, len(pre) - 1024, 1024):
        if pre[at:at + 4] != b"FILE":
            continue
        r = fixup(pre[at:at + 1024])
        if r is None or not struct.unpack_from("<H", r, 22)[0] & 1:
            continue
        name, _, runs = parse_record(r)
        if name in files:
            files[name].update(at=at, number=struct.unpack_from("<I", r, 44)[0], runs=runs)

    got = set()
    for folder, _, names in os.walk(outdir):
        for n in names:
            with open(os.path.join(folder, n), "rb") as f:
                got.add(hashlib.sha256(f.read()).hexdigest())
    lost = {n: v for n, v in files.items() if v["sha"] not in got}
    # Độ chính xác của phần ghép theo kích thước: so từng file với bản gốc cùng tên.
    with open(listing + ".deleted", encoding="utf-8") as f:
        deleted = {n.rsplit("\\", 1)[1]: sha for n, sha in json.load(f).items()}
    truth = {**deleted, **{n: v["sha"] for n, v in files.items()}}
    right = wrong = old = 0
    owner = {sha: n for n, sha in truth.items()}
    for folder, _, names in os.walk(outdir):
        if "unverified_content" not in folder:
            continue
        for n in names:
            with open(os.path.join(folder, n), "rb") as f:
                data = f.read()
            sha = hashlib.sha256(data).hexdigest()
            ok = truth.get(n) == sha
            if not ok:
                real = owner.get(sha)
                print(f"SAI: tên '{n}' ({'đã xoá trước format' if n in deleted else 'còn lúc format'}), "
                      f"{len(data)} byte; nội dung thật là của {real!r}"
                      + (f" ({'đã xoá' if real in deleted else 'còn'})" if real else ""))
            right += ok
            wrong += not ok
            old += ok and n in deleted
    print(f"ghép theo kích thước và loại: đúng {right} (trong đó {old} file đã xoá "
          f"trước format), sai {wrong}")
    known = {n: v for n, v in files.items() if "number" in v}
    print(f"cluster {cluster}; file {len(files)}, tìm thấy record trước format {len(known)}")
    print(f"fz lấy lại đúng nội dung {len(files) - len(lost)}; CHƯA lấy được {len(lost)}")

    def count(predicate):
        total = {}
        for v in lost.values():
            key = predicate(v)
            total[key] = total.get(key, 0) + 1
        return dict(sorted(total.items(), key=str))

    def record_state(v):
        if "at" not in v:
            return "không rõ"
        now = post[v["at"]:v["at"] + 1024]
        return "record còn" if now == pre[v["at"]:v["at"] + 1024] else "record mất"

    def data_state(v):
        if "number" not in v:
            return "không rõ"
        if v["runs"] is None:
            return "resident (mất cùng record)"
        spans = [(start + l * cluster, n * cluster) for l, n in v["runs"]]
        data = b"".join(post[x:x + n] for x, n in spans)[:v["size"]]
        return "nội dung còn nguyên" if hashlib.sha256(data).hexdigest() == v["sha"] else "nội dung bị ghi đè"

    print("file chưa lấy được, theo record:", count(record_state))
    print("file chưa lấy được, theo dữ liệu trên đĩa:", count(data_state))
    print("file chưa lấy được, theo loại:", count(lambda v: v["kind"]))

    # INDX: còn tên và kích thước đúng không?
    indx_ok = indx_name = 0
    usn_files = 0
    everywhere = name_positions(post, lost)
    for name, v in lost.items():
        needle = name.encode("utf-16-le")
        in_indx = right = in_usn = False
        for p in everywhere[name]:
            block = p - (p - start) % 4096
            if post[block:block + 4] == b"INDX":
                in_indx = True
                right |= struct.unpack_from("<Q", post, p - 0x42 + 0x30)[0] == v["size"]
            if struct.unpack_from("<HH", post, p - 56) == (2, 0) and \
                    struct.unpack_from("<HH", post, p - 4) == (len(needle), 60):
                in_usn = True
        indx_name += in_indx
        indx_ok += right
        usn_files += in_usn
    print(f"file chưa lấy được: có tên trong INDX {indx_name}, INDX ghi đúng kích thước {indx_ok}, "
          f"có trong $UsnJrnl {usn_files}")

    # Tên thư mục gốc còn ở đâu?
    for root in ROOTS:
        needle = root.encode("utf-16-le")
        places = {}
        for p in positions(post, needle):
            block = p - (p - start) % 4096
            if struct.unpack_from("<HH", post, p - 56) == (2, 0) and \
                    struct.unpack_from("<HH", post, p - 4) == (len(needle), 60):
                kind = "USN"
            elif post[block:block + 4] == b"INDX":
                kind = "INDX"
            else:
                record = p - (p - start) % 1024
                kind = "FILE" if post[record:record + 4] == b"FILE" else "khác"
            places[kind] = places.get(kind, 0) + 1
        print(f"thư mục gốc '{root}': {places or 'không còn'}")

    # Ứng viên carve: đúng chỗ, đúng độ dài? Và kích thước + đuôi có đủ để gán tên không?
    found = {}
    with open(carved, encoding="utf-8", errors="replace") as f:
        for line in f:
            parts = line.split("\t")
            if len(parts) >= 3 and "." in parts[2]:
                offset, ext = parts[2].split(".", 1)
                found.setdefault((int(offset), int(parts[1])), ext)
    hit = unique = 0
    for v in lost.values():
        if v.get("runs"):
            key = (start + v["runs"][0][0] * cluster, v["size"])
            if key in found:
                hit += 1
                same = [1 for (_, n), e in found.items() if n == v["size"] and e == found[key]]
                unique += len(same) == 1
    print(f"carve tìm đúng vị trí và độ dài: {hit}; trong đó kích thước + đuôi là duy nhất: {unique}")

    # Suy luận vị trí theo khoảng trống giữa hai record còn sống (không đọc nội dung).
    alive = sorted((v for v in known.values() if record_state(v) == "record còn" and v["runs"]),
                   key=lambda v: v["number"])
    claimed = {c for v in alive for l, n in v["runs"] for c in range(l, l + n)}
    gone = sorted((v for v in lost.values() if record_state(v) == "record mất" and v.get("runs")),
                  key=lambda v: v["number"])
    right = wrong = 0
    if alive and gone:
        # File mất nằm ở các record đầu: xếp lùi từ file còn sống đầu tiên.
        cursor = alive[0]["runs"][0][0]
        for v in reversed([v for v in gone if v["number"] < alive[0]["number"]]):
            need = -(-v["size"] // cluster)
            lcn = cursor - need
            while lcn > 0 and any(c in claimed for c in range(lcn, lcn + need)):
                lcn -= 1
            at = start + lcn * cluster
            data = post[at:at + v["size"]]
            ok = hashlib.sha256(data).hexdigest() == v["sha"]
            right += ok
            wrong += not ok
            cursor = lcn
    print(f"suy luận theo thứ tự record: đúng {right}, sai {wrong}")


if __name__ == "__main__":
    {"make": make, "analyze": analyze}[sys.argv[1]](*sys.argv[2:])
