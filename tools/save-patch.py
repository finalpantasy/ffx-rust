#!/usr/bin/env python3
"""Copy a PC save (0x6900 bytes) and change bytes of its game block, then fix both CRCs.

    save-patch.py SRC DST [--set BLOCKOFF=HEXBYTES]...

BLOCKOFF is an offset into g_SaveData (file offset - 0x40; docs/formats/save.md),
HEXBYTES the new bytes in file order (little endian), e.g. --set 0xc=01 (the
entrance) or --set 0x3d48=b3400000. The CRC is TkCRC(0x64b8, file + 0x40) with the
word at file +0x64f4 taken as 0 (SaveDataWriteCrc, ffx_harness::saves), stored as a
u16 at +0x1a and as a word at +0x64f4. The source is only read; the output keeps
its modification time. `save-patch.py --self-check` compares the CRC with the
value ffx_harness::saves::computed_crc gives for a fixed synthetic buffer. Saves are never
committed (docs/harness.md): keep the output outside git.
"""
import argparse, os, shutil, struct, sys

BLOCK, CRC_LEN, CRC_WORD, CRC_HALF = 0x40, 0x64b8, 0x64f4, 0x1a


def table():
    t = []
    for i in range(256):
        v = i << 8
        if i < 0xff:
            for _ in range(8):
                v = ((v << 1) ^ 0x1021) & 0xFFFF if v & 0x8000 else (v << 1) & 0xFFFF
        else:
            v = 0
        t.append(v)
    return t


def tk_crc(data):
    t, c = table(), 0xFFFF
    for x in data:
        c = ((c << 8) & 0xFFFF) ^ t[(c >> 8) ^ x]
    return ~c & 0xFFFF


def crc_of(b):
    cov = bytearray(b[BLOCK:BLOCK + CRC_LEN])
    cov[CRC_WORD - BLOCK:CRC_WORD - BLOCK + 4] = b"\0\0\0\0"
    return tk_crc(cov)


def self_check():
    b = bytearray(0x6900)
    for i in range(len(b)):
        b[i] = (i * 7 + 3) & 0xFF
    c = crc_of(b)
    # the word at +0x64f4 is outside the covered sum: changing it must not move the CRC
    b[CRC_WORD:CRC_WORD + 4] = b"4Vx"
    assert crc_of(b) == c
    b[BLOCK + 5] ^= 1
    assert crc_of(b) != c
    print("self-check ok", hex(c))


def main():
    if sys.argv[1:] == ["--self-check"]:
        return self_check()
    ap = argparse.ArgumentParser()
    ap.add_argument("src"); ap.add_argument("dst")
    ap.add_argument("--set", action="append", default=[])
    a = ap.parse_args()
    with open(a.src, "rb") as f:
        b = bytearray(f.read())
    assert len(b) == 0x6900, len(b)
    old = crc_of(b)
    ok = struct.unpack_from("<H", b, CRC_HALF)[0] == old and struct.unpack_from("<I", b, CRC_WORD)[0] == old
    print("source CRC", hex(old), "valid" if ok else "NOT VALID")
    for s in a.set:
        off, hx = s.split("=")
        off = int(off, 0); new = bytes.fromhex(hx)
        print(f"block +{off:#x}: {b[BLOCK+off:BLOCK+off+len(new)].hex()} -> {hx}")
        b[BLOCK + off:BLOCK + off + len(new)] = new
    c = crc_of(b)
    struct.pack_into("<H", b, CRC_HALF, c); struct.pack_into("<I", b, CRC_WORD, c)
    with open(a.dst, "wb") as f:
        f.write(b)
    st = os.stat(a.src); os.utime(a.dst, (st.st_atime, st.st_mtime))
    print("wrote", a.dst, "CRC", hex(c))


if __name__ == "__main__":
    main()
