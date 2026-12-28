"""Verify the bundled files in a solid LZMA Inno Setup installer without running it."""

import lzma
import sys
from pathlib import Path

BRANCH_BYTES = 5  # One opcode byte followed by a signed rel32 displacement.
LZMA_SIGNATURE = b"zlb\x1a"
LZMA_PROPERTIES = 5


def stored_driver(source):
    # Inno normalizes relative x86 CALL/JMP operands before LZMA compression.
    # The two pinned SYS images each fit in one 64 KiB filter block.
    data = bytearray(source)
    position = 0
    while position + BRANCH_BYTES <= len(data):
        if data[position] not in (0xE8, 0xE9):
            position += 1
            continue
        # Inno transforms only displacements whose high byte is a sign extension.
        # Add the address of the next instruction modulo 24 bits.
        if data[position + 4] in (0, 0xFF):
            offset = int.from_bytes(data[position + 1 : position + 4], "little")
            data[position + 1 : position + 4] = (
                (offset + position + BRANCH_BYTES) & 0xFFFFFF
            ).to_bytes(3, "little")
            if offset & 0x800000:
                data[position + 4] ^= 0xFF
        position += BRANCH_BYTES
    return data


def verify(installer, root):
    image = installer.read_bytes()
    start = image.index(LZMA_SIGNATURE) + len(LZMA_SIGNATURE)
    # Inno stores the five LZMA properties without an uncompressed size.
    # Eight 0xff bytes tell the standalone decoder the size is unknown.
    stream = image[start : start + LZMA_PROPERTIES] + b"\xff" * 8 + image[start + LZMA_PROPERTIES :]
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
        if not source or (
            source not in payload
            and (path.suffix != ".sys" or stored_driver(source) not in payload)
        ):
            raise ValueError(f"Missing or mismatched installer file: {path}")
    print("PASS: ASIOVADPRO 2016 and 2017 SYS, CAT and both INF layouts in installer")


if __name__ == "__main__":
    verify(Path(sys.argv[1]), Path(sys.argv[2]))
