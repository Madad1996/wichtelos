#!/usr/bin/env python3
"""Build a small, playable Freedoom WAD subset for the rkos system package.

The rkos bootloader refuses packages larger than 16 MiB, while the complete
`freedoom1.wad` is ~28 MiB. This tool copies only what E1M1 needs:

  * the E1M1 marker plus THINGS..BLOCKMAP,
  * PLAYPAL, TEXTURE1/TEXTURE2 and PNAMES,
  * the patches referenced by the textures used in E1M1,
  * the 64x64 flats used by E1M1 sectors,
  * one sprite frame per thing type (the first frame the renderer picks).

The output is a valid IWAD that the unmodified rkos Doom app can stream. The
full WAD can still be dropped on a writable mount at /roms/freedoom1.wad; the
app prefers that path when present.

usage: scripts/make-doom-wad.py <freedoom1.wad> <out.wad>
"""
import os
import struct
import sys

MAP_LUMPS = [
    "THINGS",
    "LINEDEFS",
    "SIDEDEFS",
    "VERTEXES",
    "SEGS",
    "SSECTORS",
    "NODES",
    "SECTORS",
    "REJECT",
    "BLOCKMAP",
]

# Thing type -> sprite base (kept in sync with crates/doom/src/game.rs).
THING_SPRITES = {
    3004: "POSS", 9: "SPOS", 3001: "TROO", 3002: "SARG", 3006: "SKUL",
    3005: "HEAD", 3003: "BOSS", 65: "CPOS", 66: "SKEL", 67: "FATT",
    68: "BSPI", 69: "VILE", 71: "PAIN", 72: "BOS2", 16: "CYBR", 7: "SPID",
    2011: "STIM", 2012: "MEDI", 2014: "BONU", 2015: "BON2", 2018: "ARM1",
    2019: "ARM2", 2013: "SOUL", 2022: "PINV", 2023: "PSTR", 2048: "CLIP",
    2049: "SHEL", 2050: "CELL", 2051: "ROCK", 2046: "BPAK", 2047: "SBOX",
    2045: "CELP", 2044: "BROK", 8: "BPAK", 2001: "SHOT", 2002: "MGUN",
    2003: "LAUN", 2004: "PLAS", 2005: "BFUG", 2006: "CSAW", 2007: "MGUN",
    2035: "BAR1", 47: "FCAN", 2010: "COLU", 2028: "COLU", 43: "TRE1",
    54: "ELEC", 48: "ELEC", 60: "GOR1", 58: "GOR1", 10: "POL1",
    20: "POL1", 21: "POL1", 24: "POL1", 26: "POL1", 17: "FIRE",
}


def read_wad(path):
    data = open(path, "rb").read()
    if len(data) < 12 or data[:4] not in (b"IWAD", b"PWAD"):
        raise SystemExit(f"{path}: not a WAD")
    count, diroff = struct.unpack_from("<ii", data, 4)
    lumps = []
    for i in range(count):
        pos, size, name = struct.unpack_from("<ii8s", data, diroff + i * 16)
        lumps.append((name.rstrip(b"\0").decode("ascii", "replace"), pos, size))
    return data, lumps


def main():
    if len(sys.argv) != 3:
        raise SystemExit(__doc__)
    src, dst = sys.argv[1], sys.argv[2]
    data, lumps = read_wad(src)
    # Keep the first occurrence: E1M1 is the first map, and every map repeats
    # the section names (SECTORS, LINEDEFS, ...).
    index = {}
    for i, (name, _, _) in enumerate(lumps):
        index.setdefault(name, i)

    def get(name):
        i = index[name]
        _, pos, size = lumps[i]
        return data[pos:pos + size]

    if "E1M1" not in index:
        raise SystemExit("no E1M1 marker")
    wanted = ["E1M1"] + MAP_LUMPS
    for name in MAP_LUMPS:
        if name not in index:
            raise SystemExit(f"missing map lump {name}")

    sidedefs = get("SIDEDEFS")
    textures = set()
    for offset in range(0, len(sidedefs) - 29, 30):
        record = sidedefs[offset:offset + 30]
        for a, b in ((4, 12), (12, 20), (20, 28)):
            name = record[a:b].rstrip(b"\0").decode("ascii", "replace")
            if name and name != "-":
                textures.add(name)

    sectors = get("SECTORS")
    flats = set()
    for offset in range(0, len(sectors) - 25, 26):
        record = sectors[offset:offset + 26]
        for a, b in ((4, 12), (12, 20)):
            name = record[a:b].rstrip(b"\0").decode("ascii", "replace")
            if name and name != "F_SKY1":
                flats.add(name)

    pnames_data = get("PNAMES")
    patch_count = struct.unpack_from("<i", pnames_data)[0]
    pnames = [
        pnames_data[4 + i * 8:4 + i * 8 + 8].rstrip(b"\0").decode("ascii", "replace")
        for i in range(patch_count)
    ]

    definitions = {}
    for lump_name in ("TEXTURE1", "TEXTURE2"):
        if lump_name not in index:
            continue
        texture_data = get(lump_name)
        count = struct.unpack_from("<i", texture_data)[0]
        for i in range(count):
            offset = struct.unpack_from("<i", texture_data, 4 + i * 4)[0]
            header = texture_data[offset:offset + 22]
            name = header[:8].rstrip(b"\0").decode("ascii", "replace")
            patch_total = struct.unpack_from("<h", header, 20)[0]
            patches = []
            for p in range(patch_total):
                base = offset + 22 + p * 10
                _, _, patch_index = struct.unpack_from("<hhH", texture_data, base)
                patches.append(pnames[patch_index])
            definitions[name] = patches

    patches = set()
    for name in textures:
        patches.update(definitions.get(name, ()))

    things = get("THINGS")
    thing_types = {
        struct.unpack_from("<hhHHH", things, offset)[3]
        for offset in range(0, len(things) - 9, 10)
    }
    sprite_bases = {THING_SPRITES[t] for t in thing_types if t in THING_SPRITES}
    sprites = set()
    for base in sprite_bases:
        for frame in "ABCD":
            found = False
            for rotation in range(9):
                name = f"{base}{frame}{rotation}"
                if name in index:
                    sprites.add(name)
                    found = True
                    break
            if found:
                break

    resources = ["PLAYPAL", "TEXTURE1", "TEXTURE2", "PNAMES"]
    wanted.extend(resources)
    wanted.extend(sorted(patches))
    wanted.extend(sorted(flats))
    wanted.extend(sorted(sprites))
    # Keep order, drop duplicates/missing lumps.
    final = []
    seen = set()
    for name in wanted:
        if name in seen or name not in index:
            continue
        seen.add(name)
        final.append(name)

    out = bytearray(b"IWAD" + b"\0" * 8)
    directory = bytearray()
    for name in final:
        _, pos, size = lumps[index[name]]
        raw = data[pos:pos + size]
        directory += struct.pack("<ii8s", len(out), size, name.encode("ascii")[:8].ljust(8, b"\0"))
        out += raw
    diroff = len(out)
    out += directory
    struct.pack_into("<ii", out, 4, len(final), diroff)
    os.makedirs(os.path.dirname(os.path.abspath(dst)), exist_ok=True)
    open(dst, "wb").write(out)
    print(
        f"doom-wad: {dst} {len(out)} bytes, {len(final)} lumps "
        f"({len(patches)} patches, {len(flats)} flats, {len(sprites)} sprites)"
    )


if __name__ == "__main__":
    main()
