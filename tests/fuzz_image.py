#!/usr/bin/env python3
"""Làm hỏng ngẫu nhiên vùng boot và MFT của image thật; fz không được panic hay treo.

Chạy bản debug để bắt cả tràn số.
"""
import os, random, shutil, subprocess, sys, tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
FZ = os.path.join(ROOT, "target", "debug", "fz")
ROUNDS = int(sys.argv[1]) if len(sys.argv) > 1 else 500

work = tempfile.mkdtemp()
base, case = os.path.join(work, "base.img"), os.path.join(work, "case.img")
with open(base, "wb") as f:
    f.truncate(16 << 20)
subprocess.run(["mkntfs", "-F", "-q", "-c", "4096", base], check=True, capture_output=True)
for i in range(40):
    src = os.path.join(work, "f")
    with open(src, "wb") as f:
        f.write(os.urandom(random.choice([10, 600, 5000])))
    subprocess.run(["ntfscp", "-f", base, src, f"$I{i:06d}"], check=True, capture_output=True)

image = open(base, "rb").read()
# Vị trí các FILE record.
records = [o for o in range(0, len(image), 1024) if image[o:o + 4] == b"FILE"]
codes, bad = {}, []
for n in range(ROUNDS):
    rng = random.Random(n)
    data = bytearray(image)
    for _ in range(rng.choice([1, 4, 16, 64])):
        start = 0 if rng.random() < 0.05 else rng.choice(records)
        at = start + rng.randrange(0, 512)
        width = rng.choice([1, 2, 4, 8])
        data[at:at + width] = rng.choice([b"\0", b"\xff", os.urandom(1)]) * width
    with open(case, "wb") as f:
        f.write(data)
    for args in (["info", case], ["scan-recycle", case], ["scan-deleted", case],
                 ["scan-volume", case], ["scan-partitions", case],
                 ["scan-remnants", case], ["carve", case]):
        try:
            p = subprocess.run([FZ, *args], capture_output=True, timeout=20)
            code = p.returncode
        except subprocess.TimeoutExpired:
            code = "timeout"
        codes[code] = codes.get(code, 0) + 1
        if code not in (0, 1):
            bad.append((n, args[0], code))
shutil.rmtree(work)
print(f"{ROUNDS} biến thể, mã thoát: {codes}")
print("KẾT QUẢ:", "ĐẠT" if not bad else f"LỖI {bad[:10]}")
sys.exit(bool(bad))
