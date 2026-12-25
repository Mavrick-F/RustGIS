#!/usr/bin/env python3
"""Makes the test files here with OpenJPEG's opj_compress (2.5.0) from a synthetic picture, and a
few variants opj_compress can't write by moving their marker segments around.

    python3 make.py            writes *.j2k next to this script

expected.txt then comes from
    cargo run --release -p rustgis-jpeg2000 --example against_openjpeg -- --reduce all --hash *.j2k
whose hashes are of opj_decompress's samples; a variant has its original's.

original.txt, written here, has the same hashes of the pictures themselves for lossless files that
opj_decompress 2.5.0 reads wrongly: a region of interest with arithmetic coding bypass. With the
bypass or the region left out, or by this crate, the same pictures come back exactly.
"""
import math
import os
import struct
import subprocess
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))


def picture(w, h, comps, bits, signed):
    """Smooth shapes, an edge and a little noise."""
    out, seed = bytearray(), 1
    top = (1 << bits) - 1
    for c in range(comps):
        for y in range(h):
            for x in range(w):
                seed = (seed * 1103515245 + 12345) & 0x7FFFFFFF
                v = 0.5 + 0.3 * math.sin((x + 7 * c) / 9) * math.cos(y / (7 + c))
                v += 0.15 if (x * 2 + y) % 53 < 20 else 0
                v = int(v * top) + (seed >> 16) % (1 + (top >> 5))
                v = min(max(v, 0), top) - ((1 << (bits - 1)) if signed else 0)
                out += (v & 0xFFFF).to_bytes(2, "big") if bits > 8 else bytes([v & 0xFF])
    return bytes(out)


def compress(name, w, h, comps, bits, signed, *options):
    with tempfile.TemporaryDirectory() as d:
        raw = os.path.join(d, "p.raw")
        with open(raw, "wb") as f:
            f.write(picture(w, h, comps, bits, signed))
        out = os.path.join(d, "o.j2k")
        form = f"{w},{h},{comps},{bits},{'s' if signed else 'u'}"
        subprocess.run(["opj_compress", "-i", raw, "-o", out, "-F", form, *options],
                       check=True, stdout=subprocess.DEVNULL)
        with open(out, "rb") as f:
            data = f.read()
    save(name, data)
    return data


def hashed(comps, w, h, bits):
    """FNV-1a of an unsigned picture's samples as 32-bit little-endian integers."""
    raw, v = picture(w, h, comps, bits, False), 0xCBF29CE484222325
    size = 2 if bits > 8 else 1
    for i in range(0, len(raw), size):
        for b in int.from_bytes(raw[i:i + size], "big").to_bytes(4, "little"):
            v = ((v ^ b) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return f"{v:016x}"


def save(name, data):
    with open(os.path.join(HERE, name + ".j2k"), "wb") as f:
        f.write(data)


def segments(data, at, stop):
    """Marker segments (marker, body) up to the marker `stop`, and where that is."""
    out = []
    while True:
        m, n = struct.unpack(">HH", data[at:at + 4])
        if m == stop:
            return out, at
        out.append((m, data[at + 4:at + 2 + n]))
        at += 2 + n


def split(data):
    """The main header's segments, and each tile-part as [tile, number, count, segments, body]."""
    main, at = segments(data, 2, 0xFF90)
    parts = []
    while data[at:at + 2] == b"\xff\x90":
        tile, size, number, count = struct.unpack(">HIBB", data[at + 4:at + 12])
        inner, body = segments(data, at + 12, 0xFF93)
        parts.append([tile, number, count, inner, data[body + 2:at + size]])
        at += size
    return main, parts


def segment(marker, body):
    return struct.pack(">HH", marker, len(body) + 2) + body


def join(main, parts, open_end=False):
    out = b"\xff\x4f" + b"".join(segment(m, b) for m, b in main)
    for i, (tile, number, count, inner, body) in enumerate(parts):
        rest = b"".join(segment(m, b) for m, b in inner) + b"\xff\x93" + body
        size = 0 if open_end and i == len(parts) - 1 else 12 + len(rest)
        out += segment(0xFF90, struct.pack(">HIBB", tile, size, number, count)) + rest
    return out + b"\xff\xd9"


def unpack_headers(part):
    """Takes the packet headers out of a tile-part written with SOP, EPH and PLT."""
    lengths, v = [], 0
    for b in b"".join(b[1:] for m, b in part[3] if m == 0xFF58):
        v = (v << 7) | (b & 127)
        if b < 128:
            lengths.append(v)
            v = 0
    headers, bodies, at = b"", b"", 0
    for n in lengths:
        packet = part[4][at:at + n]
        end = packet.index(b"\xff\x92") + 2
        headers += packet[6:end]
        bodies += packet[:6] + packet[end:]
        at += n
    part[3] = [s for s in part[3] if s[0] != 0xFF58]
    part[4] = bodies
    return headers


def main():
    c = compress
    c("lrcp_53_tiles_precincts", 96, 75, 1, 15, False, "-t", "41,33", "-n", "4", "-c", "[32,32]", "-b", "16,16", "-PLT")
    c("rlcp_97_rgb_layers", 80, 61, 3, 8, False, "-I", "-p", "RLCP", "-n", "4", "-r", "40,15,6", "-b", "32,32")
    c("rpcl_offsets_subsampled", 70, 66, 3, 8, False, "-p", "RPCL", "-n", "4", "-s", "2,2", "-mct", "0", "-d", "13,7",
      "-T", "5,3", "-t", "47,50", "-c", "[32,64],[32,32]", "-b", "16,16")
    c("pcrl_97_16_signed", 64, 49, 2, 16, True, "-I", "-p", "PCRL", "-n", "3", "-r", "10,4", "-c", "[32,32]", "-b", "16,16")
    c("cprl_53_12_sop_eph", 60, 60, 2, 12, False, "-p", "CPRL", "-n", "3", "-c", "[32,32]", "-SOP", "-EPH", "-b", "16,16")
    for style, name in [(1, "bypass"), (2, "reset"), (4, "termall"), (8, "causal"), (16, "predictable"), (32, "segsym"), (63, "all")]:
        c(f"style_{name}", 50, 43, 1, 12, False, "-M", str(style), "-n", "3", "-b", "32,32", "-r", "3,1")
    c("roi", 40, 40, 1, 8, False, "-ROI", "c=0,U=11", "-n", "3", "-b", "16,16")
    c("roi_wide", 40, 40, 1, 16, False, "-ROI", "c=0,U=20", "-n", "3", "-b", "16,16")
    lines = []
    for name, bits, options in [("roi_bypass", 8, ["-M", "1", "-ROI", "c=1,U=11"]),
                                ("roi_bypass_small_shift", 8, ["-M", "1", "-ROI", "c=1,U=2"]),
                                ("roi_bypass_termall_layers", 12, ["-M", "5", "-ROI", "c=0,U=14", "-r", "8,3,1"])]:
        c(name, 40, 36, 2, bits, False, "-n", "3", "-b", "16,16", *options)
        lines.append(f"{name}.j2k 0 {hashed(2, 40, 36, bits)}\n")
    with open(os.path.join(HERE, "original.txt"), "w") as f:
        f.writelines(lines)
    c("poc", 60, 50, 1, 8, False, "-n", "4", "-r", "8,1", "-c", "[32,32]", "-b", "16,16",
      "-POC", "T1=0,0,2,2,1,LRCP/T1=2,0,2,4,1,PCRL")
    c("one_pixel_wide", 1, 37, 1, 8, False, "-n", "3", "-d", "3,2")
    c("one_bit", 40, 30, 1, 1, False, "-n", "3")
    # Large enough for several threads to share the wavelet.
    c("large_53", 500, 1100, 1, 8, False, "-r", "80", "-d", "3,5")
    c("large_97", 500, 1100, 1, 8, False, "-r", "80", "-d", "2,7", "-I")
    c("no_levels", 40, 30, 1, 8, False, "-n", "1", "-b", "4,4")

    base = c("tlm_parts", 90, 60, 1, 12, False, "-t", "50,50", "-n", "4", "-TP", "R", "-TLM", "-p", "RLCP", "-b", "16,16")
    main_, parts = split(base)
    plain = [s for s in main_ if s[0] != 0xFF55]
    save("tlm_parts.interleaved", join(plain, sorted(parts, key=lambda p: p[1])))
    save("tlm_parts.reversed", join(plain, sorted(parts, key=lambda p: -p[1])))
    save("tlm_parts.open_end", join(plain, parts, open_end=True))
    save("tlm_parts.miscounted", join(plain, [[t, n, k - 1, s, b] for t, n, k, s, b in parts]))
    save("tlm_parts.wrong_list", join(main_, sorted(parts, key=lambda p: p[1])))

    c("layer_parts", 60, 44, 1, 8, False, "-t", "40,44", "-n", "3", "-TP", "L", "-p", "LRCP", "-r", "20,8,3,1", "-b", "16,16")

    base = c("packed", 90, 60, 3, 8, False, "-t", "50,50", "-n", "3", "-SOP", "-EPH", "-PLT", "-r", "10,1", "-b", "16,16")
    main_, parts = split(base)
    lengths = [b"".join(b[1:] for m, b in p[3] if m == 0xFF58) for p in parts]
    assert all(len(n) < 256 for n in lengths)
    plm = b"\0" + b"".join(bytes([len(n)]) + n for n in lengths)
    bare = [[t, n, k, [s for s in g if s[0] != 0xFF58], b] for t, n, k, g, b in parts]
    save("packed.plm", join(main_ + [(0xFF57, plm)], bare))
    headers = [unpack_headers(p) for p in parts]
    ppt = [[t, n, k, [(0xFF61, b"\0" + h[:50]), (0xFF61, b"\1" + h[50:])], b] for (t, n, k, _, b), h in zip(parts, headers)]
    save("packed.ppt", join(main_, ppt))
    ppm = b"".join(struct.pack(">I", len(h)) + h for h in headers)
    save("packed.ppm", join(main_ + [(0xFF60, b"\0" + ppm[:101]), (0xFF60, b"\1" + ppm[101:])], parts))

    base = c("per_component", 60, 44, 3, 8, False, "-I", "-n", "4", "-r", "5", "-b", "16,16")
    main_, parts = split(base)
    cod = dict(main_)[0xFF52]
    qcd = dict(main_)[0xFF5C]
    own = [(0xFF53, bytes([i, 0]) + cod[5:]) for i in range(3)] + [(0xFF5D, bytes([i]) + qcd) for i in range(3)]
    # Defaults no component uses: 4 by 4 blocks, bypass, one step size.
    other = [(0xFF52, cod[:6] + bytes([0, 0, 1]) + cod[9:]), (0xFF5C, bytes([0x21, 0x40, 0]))]
    keep = [s for s in main_ if s[0] not in (0xFF52, 0xFF5C)]
    save("per_component.coc_qcc", join(keep[:1] + other + own + keep[1:], parts))
    save("per_component.tile", join(keep[:1] + other + keep[1:], [[t, n, k, own + g, b] for t, n, k, g, b in parts]))


if __name__ == "__main__":
    main()
