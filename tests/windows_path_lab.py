"""Đo: sau khi xoá hẳn, tên và thư mục cha của từng file còn ở đâu trên đĩa."""
import collections, csv, json, mmap, os, random, struct, sys

LOW = (1 << 48) - 1


def make(drive, listing):
    rng = random.Random(11)
    files = []
    for top in ["Tài liệu", "Ảnh gia đình", "Kế toán"]:
        for sub in ["Năm 2025", "Năm 2026", "Năm 2026\\Quý 4"]:
            folder = f"{top}\\{sub}"
            os.makedirs(os.path.join(drive, *folder.split("\\")), exist_ok=True)
            for i in range(25):
                name = f"{folder}\\mục {len(files):04d}.dat"
                with open(os.path.join(drive, *name.split("\\")), "wb") as f:
                    f.write(rng.randbytes(rng.choice([200, 5000, 30000])))
                files.append(name)
    with open(listing, "w", encoding="utf-8") as f:
        json.dump(files, f, ensure_ascii=False)


def fill(folder, count):
    os.makedirs(folder, exist_ok=True)
    for i in range(int(count)):
        with open(os.path.join(folder, f"moi-{i:05d}.bin"), "wb") as f:
            f.write(os.urandom(3000))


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


def attributes(r):
    at = struct.unpack_from("<H", r, 20)[0]
    while at + 24 <= len(r):
        kind, size = struct.unpack_from("<II", r, at)
        if kind == 0xFFFFFFFF or size < 24 or at + size > len(r):
            return
        yield kind, r[at:at + size]
        at += size


def file_name(a):
    v = struct.unpack_from("<H", a, 20)[0]
    ref = struct.unpack_from("<Q", a, v)[0]
    return ref, a[v + 65], a[v + 66:v + 66 + 2 * a[v + 64]].decode("utf-16-le", "replace")


def runs(a):
    pos, lcn, out = struct.unpack_from("<H", a, 32)[0], 0, []
    while pos < len(a) and a[pos]:
        n, m = a[pos] & 15, a[pos] >> 4
        length = int.from_bytes(a[pos + 1:pos + 1 + n], "little")
        if m:
            lcn += int.from_bytes(a[pos + 1 + n:pos + 1 + n + m], "little", signed=True)
        out.append((lcn if m else None, length))
        pos += 1 + n + m
    return out


class Volume:
    def __init__(self, path):
        f = open(path, "rb")
        self.img = mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ)
        self.start = next(at for at in range(0, 4 << 20, 512) if self.img[at + 3:at + 11] == b"NTFS    ")
        self.cluster = struct.unpack_from("<H", self.img, self.start + 11)[0] * self.img[self.start + 13]
        first = self.start + struct.unpack_from("<Q", self.img, self.start + 48)[0] * self.cluster
        mft = self.data(fixup(self.img[first:first + 1024]))
        self.records = {}
        for n in range(len(mft) // 1024):
            raw = mft[n * 1024:n * 1024 + 1024]
            r = fixup(raw) if raw[:4] == b"FILE" else None
            if r is None:
                continue
            names = [file_name(a) for k, a in attributes(r) if k == 0x30]
            best = next((x for x in names if x[1] != 2), names[0] if names else None)
            self.records[n] = dict(raw=r, seq=struct.unpack_from("<H", r, 16)[0],
                                   used=bool(struct.unpack_from("<H", r, 22)[0] & 1),
                                   parent=best and best[0], name=best and best[2])

    def read_runs(self, a):
        size = struct.unpack_from("<Q", a, 48)[0]
        out = bytearray()
        for lcn, n in runs(a):
            if lcn is None:
                continue  # sparse: bỏ, $J phần đầu là sparse
            at = self.start + lcn * self.cluster
            out += self.img[at:at + n * self.cluster]
        return bytes(out), size

    def data(self, r, stream=""):
        for kind, a in attributes(r):
            if kind != 0x80:
                continue
            name = a[struct.unpack_from("<H", a, 10)[0]:][:2 * a[9]].decode("utf-16-le")
            if name == stream and a[8]:
                got, size = self.read_runs(a)
                return got[:size] if not stream else got
        return b""

    def path(self, number):
        parts, seen = [], set()
        while number != 5:
            e = self.records.get(number)
            if not e or e["name"] is None or number in seen:
                return None
            seen.add(number)
            parts.append(e["name"])
            number = e["parent"] & LOW
        return "\\".join(reversed(parts))


def usn_records(data):
    at = 0
    while at + 60 <= len(data):
        length, major = struct.unpack_from("<IH", data, at)
        if major == 2 and 60 <= length <= 1024 and at + length <= len(data):
            ref, parent = struct.unpack_from("<QQ", data, at + 8)
            n, off = struct.unpack_from("<HH", data, at + 56)
            yield ref, parent, data[at + off:at + off + n].decode("utf-16-le", "replace")
            at += (length + 7) & ~7
        else:
            at += 8


def log_pages(data):
    """$LogFile sau khi gỡ update sequence của từng trang RCRD, bỏ đầu trang."""
    out = bytearray()
    for at in range(0, len(data) - 4095, 4096):
        page = data[at:at + 4096]
        if page[:4] != b"RCRD":
            continue
        fixed = fixup(page)
        if fixed is not None:
            out += fixed[64:]
    return bytes(out)


def positions(data, needle):
    at = data.find(needle)
    while at >= 0:
        yield at
        at = data.find(needle, at + 2)


def analyze(before, after, listing, report):
    with open(listing, encoding="utf-8") as f:
        files = json.load(f)
    old, new = Volume(before), Volume(after)
    by_path = {old.path(n): n for n, e in old.records.items() if e["used"]}
    truth = {p: by_path[p] for p in files if p in by_path}
    print(f"file xoá: {len(files)}, tìm thấy trước khi xoá: {len(truth)}")
    parent_ref = {p: old.records[n]["parent"] for p, n in truth.items()}
    dirs = {}  # số record thư mục -> đường dẫn
    for p, n in truth.items():
        dirs[parent_ref[p] & LOW] = p.rsplit("\\", 1)[0]

    # fz hiện tại
    with open(report, encoding="utf-8-sig") as f:
        rows = list(csv.DictReader(f))
    got = {r["original_path"] for r in rows}
    right = [p for p in truth if p in got]
    timed = {r["original_path"] for r in rows if r["deleted_utc"]}
    print(f"fz hiện tại đúng đường dẫn: {len(right)}/{len(truth)}, có thời điểm xoá: "
          f"{sum(p in timed for p in truth)}")
    # Đường dẫn trong thư mục đã xoá nhưng không phải file thật nào: báo sai.
    tops = tuple({p.split("\\")[0] + "\\" for p in files})
    false = sorted(p for p in got if p.startswith(tops) and p not in files)
    leaked = sum("$Deleted" in p for p in got)
    print(f"đường dẫn sai trong các thư mục đã xoá: {len(false)} {false[:3]}; còn $Deleted: {leaked}")

    # MFT
    state = collections.Counter()
    examples = []
    for p, n in truth.items():
        e = new.records.get(n)
        leaf = p.rsplit("\\", 1)[1]
        if e is None or e["seq"] not in (old.records[n]["seq"], old.records[n]["seq"] + 1):
            state["record đã dùng lại"] += 1
        elif e["name"] != leaf:
            state["record còn, tên đổi/mất"] += 1
            examples.append((p, "tên hiện tại", e["name"]))
        elif new.path(n) == p:
            state["record còn, đúng đường dẫn"] += 1
        else:
            state["record còn, chuỗi cha sai"] += 1
            chain, cur = [], e["parent"] & LOW
            while cur != 5 and len(chain) < 6:
                d = new.records.get(cur)
                chain.append((cur, d and d["name"], d and d["seq"], d and d["used"]))
                if not d or d["name"] is None:
                    break
                cur = d["parent"] & LOW
            examples.append((p, "cha gốc", (parent_ref[p] & LOW, parent_ref[p] >> 48), "chuỗi nay", chain))
    print("MFT:", dict(state))
    for x in examples[:5]:
        print("   ví dụ:", x)

    # INDX, USN, LogFile: còn (tên, record cha đúng) không?
    def correct(p, ref, parent):
        return ref is None or (ref & LOW) == truth[p] and (parent & LOW) == (parent_ref[p] & LOW)

    usn = collections.defaultdict(list)
    extend = next((n for n, e in new.records.items() if e["name"] == "$UsnJrnl" and e["used"]), None)
    if extend is not None:
        for ref, parent, name in usn_records(new.data(new.records[extend]["raw"], "$J")):
            usn[name].append((ref, parent))
    log = log_pages(new.data(new.records[2]["raw"]))
    images = collections.defaultdict(list)  # bản chụp cả record trong $LogFile
    for at in positions(log, b"FILE0\x00"):
        r = bytearray(log[at:at + 1024])
        if len(r) < 1024:
            continue
        r = fixup(r) or r
        try:
            for kind, a in attributes(r):
                if kind == 0x30 and not a[8]:
                    ref, _, name = file_name(a)
                    images[name].append((None, ref))
        except (struct.error, IndexError):
            pass
    found = collections.Counter()
    for p in truth:
        leaf = p.rsplit("\\", 1)[1]
        needle = leaf.encode("utf-16-le")
        if any(correct(p, ref, parent) for ref, parent in usn.get(leaf, [])):
            found["USN"] += 1
        if any(correct(p, ref, parent) for ref, parent in images.get(leaf, [])):
            found["LogFile: bản chụp record"] += 1
        for at in positions(log, needle):
            if at >= 66 and log[at - 2] == len(leaf) and \
                    struct.unpack_from("<Q", log, at - 66)[0] & LOW == parent_ref[p] & LOW:
                found["LogFile: $FILE_NAME"] += 1
                break
        for at in positions(new.img, needle):
            block = at - (at - new.start) % 4096
            if new.img[block:block + 4] == b"INDX" and \
                    struct.unpack_from("<Q", new.img, at - 66)[0] & LOW == parent_ref[p] & LOW:
                found["INDX"] += 1
                break
    print(f"còn tên + đúng record cha (trên {len(truth)} file):",
          {k: found[k] for k in ["INDX", "USN", "LogFile: $FILE_NAME", "LogFile: bản chụp record"]})
    folders = collections.Counter()
    for number, folder in dirs.items():
        e = new.records.get(number)
        leaf = folder.rsplit("\\", 1)[-1]
        folders["tổng"] += 1
        folders["MFT còn đúng tên"] += bool(e and e["name"] == leaf)
        folders["USN có tên"] += any((ref & LOW) == number for ref, _ in usn.get(leaf, []))
        folders["LogFile có tên"] += leaf.encode("utf-16-le") in log
    print("thư mục chứa file:", dict(folders))
    print(f"$LogFile {len(log) >> 20} MiB, $UsnJrnl {sum(map(len, usn.values()))} bản ghi")


if __name__ == "__main__":
    {"make": make, "fill": fill, "analyze": analyze}[sys.argv[1]](*sys.argv[2:])
