"""So image trước và sau quick format: cái gì còn, cái gì bị xoá trắng, cái gì bị ghi đè.

python windows_format_diag.py truoc.vhd sau.vhd danh-sach.txt
"""
import mmap
import os
import struct
import sys



def boot(img, at):
    s = img[at:at + 512]
    if s[3:11] != b"NTFS    ":
        return None
    cluster = struct.unpack_from("<H", s, 11)[0] * s[13]
    return {"cluster": cluster, "mft_lcn": struct.unpack_from("<Q", s, 48)[0],
            "serial": struct.unpack_from("<Q", s, 72)[0]}


def file_name(record):
    """(tên, là thư mục) lấy từ $FILE_NAME dài nhất của một FILE record."""
    at = struct.unpack_from("<H", record, 20)[0]
    best = None
    while at + 24 <= len(record):
        kind, size = struct.unpack_from("<II", record, at)
        if kind == 0xFFFFFFFF or size < 24 or at + size > len(record):
            break
        if kind == 0x30 and record[at + 8] == 0:
            value = at + struct.unpack_from("<H", record, at + 20)[0]
            length = record[value + 64]
            name = record[value + 66:value + 66 + 2 * length].decode("utf-16-le", "replace")
            if best is None or len(name) > len(best):
                best = name
        at += size
    return best


def system_runs(img, start, b, number):
    """[(offset byte, độ dài)] của $DATA của một file hệ thống ($LogFile là record 2)."""
    at = start + b["mft_lcn"] * b["cluster"] + number * 1024
    r = bytearray(img[at:at + 1024])
    usa, count = struct.unpack_from("<HH", r, 4)
    for i in range(1, count):
        r[i * 512 - 2:i * 512] = r[usa + 2 * i:usa + 2 * i + 2]
    at = struct.unpack_from("<H", r, 20)[0]
    while struct.unpack_from("<I", r, at)[0] != 0x80:
        at += struct.unpack_from("<I", r, at + 4)[0]
    pos = at + struct.unpack_from("<H", r, at + 32)[0]
    runs, lcn = [], 0
    while r[pos]:
        n, m = r[pos] & 15, r[pos] >> 4
        length = int.from_bytes(r[pos + 1:pos + 1 + n], "little")
        lcn += int.from_bytes(r[pos + 1 + n:pos + 1 + n + m], "little", signed=True)
        runs.append((start + lcn * b["cluster"], length * b["cluster"]))
        pos += 1 + n + m
    return runs


def occurrences(img, needles, limit=64):
    """{needle: [vị trí]} trong một lượt quét, dựa trên phần đầu chung của các needle."""
    common = os.path.commonprefix(sorted(needles))
    sizes = sorted({len(n) for n in needles})
    found = {}
    at = img.find(common) if needles else -1
    while at >= 0:
        for size in sizes:
            key = img[at:at + size]
            if key in needles and len(found.get(key, ())) < limit:
                found.setdefault(key, []).append(at)
        at = img.find(common, at + 2)
    return found


def inside(at, runs):
    return any(a <= at < a + n for a, n in runs)


def logfile_report(pre, post, start, old, new, folders, files):
    """$LogFile có giữ bản sao tên thư mục và record đã mất không?"""
    before, after = system_runs(pre, start, old, 2), system_runs(post, start, new, 2)
    size = sum(n for _, n in before)
    print(f"$LogFile cũ {size >> 20} MiB tại {[a for a, _ in before]}; mới {sum(n for _, n in after) >> 20} MiB tại {[a for a, _ in after]}")
    pages = {"còn nguyên": 0, "toàn 0xFF": 0, "toàn 0": 0, "đã đổi": 0}
    for a, n in before:
        for at in range(a, a + n, 4096):
            was, now = pre[at:at + 4096], post[at:at + 4096]
            if was == now and any(was) and was != b"\xff" * 4096:
                pages["còn nguyên"] += 1
            elif now == b"\xff" * 4096:
                pages["toàn 0xFF"] += 1
            elif not any(now):
                pages["toàn 0"] += 1
            else:
                pages["đã đổi"] += 1
    print(f"trang 4 KiB của $LogFile cũ sau format: {pages}")
    for label, names in (("tên thư mục", folders), ("tên file đầu tiên", files)):
        in_pre = in_post = 0
        where = {}
        needles = {name.encode("utf-16-le") for name in names}
        earlier, later = occurrences(pre, needles), occurrences(post, needles)
        for needle in needles:
            in_pre += any(inside(at, before) for at in earlier.get(needle, []))
            found = later.get(needle, [])
            in_post += bool(found)
            for at in found:
                block = at - (at - start) % 4096
                kind = ("$LogFile" if inside(at, before) or inside(at, after)
                        else "INDX" if post[block:block + 4] == b"INDX" else "chỗ khác")
                where[kind] = where.get(kind, 0) + 1
        print(f"{label} ({len(names)}): có trong $LogFile trước format {in_pre}, "
              f"còn đâu đó sau format {in_post}, vị trí {where}")


def state(before, after):
    if before == after:
        return "còn nguyên"
    if not any(after):
        return "bị xoá trắng"
    return "bị ghi đè"


def tally(states):
    total = {}
    for s in states:
        total[s] = total.get(s, 0) + 1
    return ", ".join(f"{k}: {v}" for k, v in sorted(total.items())) or "không có"


def main():
    before_path, after_path, list_path = sys.argv[1:4]
    with open(before_path, "rb") as a, open(after_path, "rb") as b:
        pre = mmap.mmap(a.fileno(), 0, access=mmap.ACCESS_READ)
        post = mmap.mmap(b.fileno(), 0, access=mmap.ACCESS_READ)
        start = next(at for at in range(0, 4 << 20, 512) if boot(pre, at))
        old, new = boot(pre, start), boot(post, start)
        cluster = old["cluster"]
        print(f"phân vùng tại {start}; cluster {cluster}")
        print(f"MFT cũ tại LCN {old['mft_lcn']}, MFT mới tại LCN {new and new['mft_lcn']}; "
              f"serial đổi: {bool(new) and old['serial'] != new['serial']}")

        # Nội dung file: mỗi file mẫu bắt đầu bằng 16 byte riêng.
        heads = {}
        with open(list_path, encoding="utf-8-sig") as f:
            for line in f:
                head, name = line.rstrip("\r\n").split("\t", 1)
                heads[bytes.fromhex(head)] = name
        data = []
        for at in range(start, len(pre) - cluster, cluster):
            if pre[at:at + 16] in heads:
                data.append(state(pre[at:at + cluster], post[at:at + cluster]))
        print(f"cluster đầu của {len(heads)} file mẫu (tìm thấy {len(data)}): {tally(data)}")

        # MFT record và INDX của file mẫu.
        names = {n.rsplit('\\', 1)[-1] for n in heads.values()}
        records, numbers, indx, lost_names = [], {}, [], []
        for at in range(start, len(pre) - 4096, 512):
            magic = pre[at:at + 4]
            if magic == b"FILE" and (at - start) % 1024 == 0:
                record = pre[at:at + 1024]
                if file_name(record) in names:
                    s = state(record, post[at:at + 1024])
                    records.append(s)
                    if s != "còn nguyên":
                        lost_names.append(file_name(record))
                    numbers.setdefault(s, []).append(struct.unpack_from("<I", record, 44)[0])
            elif magic == b"INDX":
                indx.append(state(pre[at:at + 4096], post[at:at + 4096]))
        print(f"MFT record của file mẫu: {tally(records)}")
        for s, found in sorted(numbers.items()):
            print(f"  {s}: record số {min(found)}..{max(found)}")
        print(f"bản ghi INDX cũ: {tally(indx)}")

        folders = sorted({n.split("\\")[0] for n in heads.values() if "\\" in n})
        first = sorted(n.rsplit("\\", 1)[-1] for n in heads.values())
        first = sorted(first, key=lambda n: (len(n), n))[:40]
        logfile_report(pre, post, start, old, new, folders, first)

        # Tên của file đã mất record còn xuất hiện ở đâu sau format?
        gone = sorted({r for r in lost_names})[:200]
        places = {"trong INDX": 0, "nơi khác": 0, "không còn": 0}
        # Một lượt quét theo phần đầu chung của các tên, thay vì mỗi tên một lượt.
        needles = {n.encode("utf-16-le") for n in gone}
        common = os.path.commonprefix(sorted(needles))
        sizes = sorted({len(n) for n in needles})
        found = {}
        at = post.find(common) if needles else -1
        while at >= 0:
            for size in sizes:
                if post[at:at + size] in needles:
                    block = at - (at - start) % 4096
                    place = "trong INDX" if post[block:block + 4] == b"INDX" else "nơi khác"
                    found.setdefault(post[at:at + size], set()).add(place)
            at = post.find(common, at + 2)
        for name in needles:
            for place in found.get(name, {"không còn"}):
                places[place] += 1
        print(f"tên của {len(gone)} file mất record (lấy mẫu): {places}")


main()
