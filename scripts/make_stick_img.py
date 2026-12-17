"""Make a test "USB stick" image like scripts/make-usb.ps1 makes the real
one: GPT, a boot partition, then a QuartzOS home partition (empty).

    python scripts/make_stick_img.py build/stick.img [size_mib]
"""
import struct, sys, uuid, zlib

path = sys.argv[1]
mib = int(sys.argv[2]) if len(sys.argv) > 2 else 300
S = 512
total = mib * 1024 * 1024 // S
HOME = uuid.UUID("51a27205-3d0a-4f2e-9c62-0e5b7a1d4c33")
BASIC = uuid.UUID("ebd0a0a2-b9e5-4433-87c0-68b6b72699c7")
parts = [(BASIC, 2048, 2048 + 100 * 2048 - 1, "QUARTZOS"), (HOME, 2048 + 100 * 2048, total - 34, "QuartzOS home")]
ents = bytearray(128 * 128)
for i, (t, a, b, name) in enumerate(parts):
    e = t.bytes_le + uuid.uuid4().bytes_le + struct.pack("<QQQ", a, b, 0) + name.encode("utf-16-le").ljust(72, b"\0")
    ents[i * 128:(i + 1) * 128] = e
ecrc = zlib.crc32(ents) & 0xffffffff
def header(cur, other, ent_lba):
    h = struct.pack("<8sIIIIQQQQ16sQIII", b"EFI PART", 0x10000, 92, 0, 0, cur, other, 34, total - 34, uuid.uuid4().bytes_le, ent_lba, 128, 128, ecrc)
    crc = zlib.crc32(h) & 0xffffffff
    return (h[:16] + struct.pack("<I", crc) + h[20:]).ljust(S, b"\0")
with open(path, "wb") as f:
    f.truncate(total * S)
    mbr = bytearray(S)
    mbr[446:462] = struct.pack("<BBBBBBBBII", 0, 0, 2, 0, 0xEE, 0xFF, 0xFF, 0xFF, 1, min(total - 1, 0xFFFFFFFF))
    mbr[510:512] = b"\x55\xaa"
    f.seek(0); f.write(mbr)
    f.seek(S); f.write(header(1, total - 1, 2))
    f.seek(2 * S); f.write(ents)
    f.seek((total - 33) * S); f.write(ents)
    f.seek((total - 1) * S); f.write(header(total - 1, 1, total - 33))
print(path, total, "sectors")
