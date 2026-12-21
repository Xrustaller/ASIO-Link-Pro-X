"""Verify the bundled files in a solid LZMA Inno Setup installer without running it."""
import lzma
from pathlib import Path
import sys


def stored_driver(source):
    # Inno normalizes relative x86 CALL/JMP operands before LZMA compression.
    # The two pinned SYS images each fit in one 64 KiB filter block.
    data = bytearray(source)
    i = 0
    while i + 5 <= len(data):
        if data[i] not in (0xE8, 0xE9):
            i += 1
            continue
        if data[i + 4] in (0, 0xFF):
            offset = int.from_bytes(data[i + 1:i + 4], "little")
            data[i + 1:i + 4] = ((offset + i + 5) & 0xFFFFFF).to_bytes(3, "little")
            if offset & 0x800000:
                data[i + 4] ^= 0xFF
        i += 5
    return data


def verify(installer, root):
    image = installer.read_bytes()
    start = image.index(b"zlb\x1a") + 4
    # Inno stores the five LZMA properties without an uncompressed size.
    stream = image[start:start + 5] + b"\xff" * 8 + image[start + 5:]
    decoder = lzma.LZMADecompressor(lzma.FORMAT_ALONE, memlimit=256 << 20)
    payload = decoder.decompress(stream, max_length=64 << 20)
    if not decoder.eof:
        raise ValueError("Incomplete or oversized installer payload")
    legacy = root / "2016"
    modern = root / "16devices_2channels"
    files = [legacy / "stereo.inf", root / "4devices_8channels" / "asiovadpro.inf"]
    for folder in (legacy, modern):
        files.extend(folder / f"asiovadpro.{ext}" for ext in ("sys", "cat", "inf"))
    for path in files:
        source = path.read_bytes()
        if not source or (source not in payload and
                          (path.suffix != ".sys" or stored_driver(source) not in payload)):
            raise ValueError(f"Missing or mismatched installer file: {path}")
    print("PASS: ASIOVADPRO 2016 and 2017 SYS, CAT and both INF layouts in installer")


if __name__ == "__main__":
    verify(Path(sys.argv[1]), Path(sys.argv[2]))
