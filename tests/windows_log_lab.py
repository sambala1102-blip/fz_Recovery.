"""$LogFile còn giữ được gì mà MFT, INDX không còn: tên, thư mục cha, vị trí dữ liệu."""
import collections, json, os, random, struct, sys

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
                                    runs=mapping_bytes(e["raw"]).hex(), size=len(data))
    with open(out, "w", encoding="utf-8") as f:
        json.dump(files, f, ensure_ascii=False)
    print(f"file cần theo dõi: {len(files)}")


def analyze(image, listing):
    with open(listing, encoding="utf-8") as f:
        files = json.load(f)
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
    print("chỉ file mà MFT record đã mất:", dict(gone))


if __name__ == "__main__":
    {"make": make, "fill": fill, "truth": truth, "analyze": analyze}[sys.argv[1]](*sys.argv[2:])
