"""$LogFile còn giữ được gì mà MFT, INDX không còn: tên, thư mục cha, vị trí dữ liệu."""
import bisect, collections, csv, json, os, random, struct, sys

from windows_path_lab import LOW, Volume, attributes, file_name, fixup, log_pages, positions


def make(drive):
    rng = random.Random(23)
    for i in range(200):
        folder = os.path.join(drive, "Khách hàng", f"nhóm {i % 4}")
        os.makedirs(folder, exist_ok=True)
        with open(os.path.join(folder, f"hồ sơ {i:04d}.dat"), "wb") as f:
            f.write(rng.randbytes(rng.randrange(8000, 200000)))


def fill(folder, count, seed):
    os.makedirs(folder, exist_ok=True)
    for i in range(int(count)):
        with open(os.path.join(folder, f"khac-{seed}-{i:05d}.bin"), "wb") as f:
            f.write(os.urandom(3000))


def range_find(data, needle):
    at = data.find(needle)
    while at >= 0:
        yield at
        at = data.find(needle, at + 1)


def mapping_bytes(record):
    for kind, a in attributes(record):
        if kind == 0x80 and a[8] == 1 and a[9] == 0:
            at = pos = struct.unpack_from("<H", a, 32)[0]
            while pos < len(a) and a[pos]:
                pos += 1 + (a[pos] & 15) + (a[pos] >> 4)
            return bytes(a[at:pos + 1])
    return None


def truth(image, out):
    v = Volume(image)
    files = {}
    for n, e in v.records.items():
        if e["used"] and e["name"] and e["name"].startswith("hồ sơ "):
            data = v.data(e["raw"])
            files[e["name"]] = dict(number=n, seq=e["seq"], parent=e["parent"] & LOW,
                                    runs=mapping_bytes(e["raw"]).hex(), size=len(data),
                                    path=v.path(n))
    with open(out, "w", encoding="utf-8") as f:
        json.dump(files, f, ensure_ascii=False)
    print(f"file cần theo dõi: {len(files)}")


def log_records(log):
    """(vị trí, redo, undo, độ dài dữ liệu) của các bản ghi trông hợp lệ."""
    at = 0
    while at + 88 <= len(log):
        lsn = struct.unpack_from("<Q", log, at)[0]
        length, _, kind = struct.unpack_from("<IIi", log, at + 24)
        redo, undo = struct.unpack_from("<HH", log, at + 48)
        if lsn and kind == 1 and 40 <= length <= 65536 and redo <= 0x25 and undo <= 0x25:
            yield at, redo, undo, length
            at += 88
        else:
            at += 8


def analyze(image, listing, report=None):
    with open(listing, encoding="utf-8") as f:
        files = json.load(f)
    if report:
        with open(report, encoding="utf-8-sig") as f:
            rows = list(csv.DictReader(f))
        got = {r["original_path"]: r for r in rows}
        paths = {t["path"]: t for t in files.values()}
        right = [p for p in paths if p in got]
        sized = sum(got[p]["size"] == str(paths[p]["size"]) or "$LogFile" in got[p]["note"] for p in right)
        wrong = sorted(p for p in got if p.startswith("Khách hàng\\") and p not in paths)
        print(f"FZ đúng đường dẫn: {len(right)}/{len(paths)} (từ $LogFile: "
              f"{sum('$LogFile' in got[p]['note'] for p in right)}), đường dẫn sai: {len(wrong)} {wrong[:3]}")
    v = Volume(image)
    raw_log = v.data(v.records[2]["raw"])
    log = log_pages(raw_log)

    images = collections.defaultdict(set)  # tên -> vị trí dữ liệu trong bản chụp record
    for at in positions(log, b"FILE0\x00"):
        r = bytearray(log[at:at + 1024])
        if len(r) < 1024:
            continue
        r = fixup(r) or r
        try:
            names = [file_name(a)[2] for k, a in attributes(r) if k == 0x30 and not a[8]]
            runs = mapping_bytes(r)
        except (struct.error, IndexError):
            continue
        for name in names:
            if runs and len(runs) > 1:
                images[name].add(runs.hex())

    total = collections.Counter()
    gone = collections.Counter()
    for name, t in files.items():
        now = v.records.get(t["number"])
        reused = not now or now["name"] != name
        found = {}
        needle = name.encode("utf-16-le")
        found["tên + thư mục"] = any(
            at >= 66 and log[at - 2] == len(name)
            and struct.unpack_from("<Q", log, at - 66)[0] & LOW == t["parent"]
            for at in positions(log, needle))
        # Cận trên: chuỗi vị trí dữ liệu có nằm đâu đó trong nhật ký, dù chưa biết là của ai.
        found["vị trí dữ liệu (đâu đó)"] = log.find(bytes.fromhex(t["runs"])) >= 0
        found["tên kèm đúng vị trí (bản chụp record)"] = t["runs"] in images.get(name, ())
        total["file"] += 1
        total.update(k for k, ok in found.items() if ok)
        if reused:
            gone["file"] += 1
            gone.update(k for k, ok in found.items() if ok)
    used = sum(1 for at in range(0, len(raw_log), 4096) if raw_log[at:at + 4] == b"RCRD")
    print(f"$LogFile {len(raw_log) >> 20} MiB, trang đã dùng {used * 4 >> 10} MiB")
    print("mọi file đã xoá:", dict(total))
    records = list(log_records(log))
    starts = [r[0] for r in records]
    holder = collections.Counter()
    for t in files.values():
        needle = bytes.fromhex(t["runs"])
        for at in [x for x in range_find(log, needle)][:3]:
            i = bisect.bisect_right(starts, at) - 1
            if i >= 0 and at < starts[i] + 48 + records[i][3]:
                holder["redo 0x%02x undo 0x%02x" % records[i][1:3]] += 1
            else:
                holder["không rõ bản ghi"] += 1
    print("vị trí dữ liệu nằm trong bản ghi:", dict(holder.most_common(6)))
    ops = collections.Counter("0x%02x/0x%02x" % r[1:3] for r in records)
    print(f"số bản ghi nhật ký: {len(records)}; nhiều nhất:", dict(ops.most_common(8)))
    print("xoá attribute (0x06 redo):", sum(r[1] == 6 for r in records),
          "giải phóng record (0x03 redo):", sum(r[1] == 3 for r in records),
          "cập nhật run (0x09 redo):", sum(r[1] == 9 for r in records))
    lsns = [struct.unpack_from("<Q", log, x)[0] for x in starts]
    if lsns:
        print("LSN nhỏ nhất / lớn nhất:", min(lsns), max(lsns))
    print("chỉ file mà MFT record đã mất:", dict(gone))


if __name__ == "__main__":
    {"make": make, "fill": fill, "truth": truth, "analyze": analyze}[sys.argv[1]](*sys.argv[2:])
