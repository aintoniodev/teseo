"""Recorta LiberationSerif-Regular a lo que las TeX Gyre Termes no traen (cirílico,
griego y algunos signos) de los caracteres que usan las fuentes sin incrustar.

Se quedan los contornos sin instrucciones de ajuste y las tablas que lee Teseo
(head, maxp, hhea, hmtx, loca, glyf, cmap, post). El resultado es una versión
modificada: no lleva el nombre reservado de la original (SIL OFL 1.1, cláusula 3).
Uso: python3 recortar.py LiberationSerif-Regular.ttf TeseoSerif.ttf
"""
import struct
import sys

RANGES = [(0x138, 0x138), (0x149, 0x149), (0x166, 0x167), (0x2C8, 0x2D7), (0x384, 0x390),
          (0x3AA, 0x3B0), (0x3CA, 0x3CE), (0x401, 0x45F), (0x490, 0x491), (0x2012, 0x2012),
          (0x2015, 0x2015), (0x2017, 0x2017), (0x201B, 0x201B), (0x201F, 0x201F),
          (0x202A, 0x202F), (0x2032, 0x2034), (0x203C, 0x203E), (0x2194, 0x2195),
          (0x2206, 0x2206), (0x220F, 0x220F), (0x2219, 0x2219), (0x221F, 0x221F),
          (0x2229, 0x222B), (0x2261, 0x2262), (0x25A0, 0x25A1), (0x25AA, 0x25B2),
          (0x25BA, 0x25BC), (0x25C4, 0x25C4), (0x25CB, 0x25CF)]

data = open(sys.argv[1], "rb").read()
u16 = lambda at: struct.unpack_from(">H", data, at)[0]
i16 = lambda at: struct.unpack_from(">h", data, at)[0]
u32 = lambda at: struct.unpack_from(">I", data, at)[0]
tables = {}
for k in range(u16(4)):
    at = 12 + 16 * k
    tables[data[at:at + 4]] = data[u32(at + 8):u32(at + 8) + u32(at + 12)]

# cmap (3,1), formato 4.
cmap = tables[b"cmap"]
chars = {}
for k in range(struct.unpack_from(">H", cmap, 2)[0]):
    platform, encoding, offset = struct.unpack_from(">HHI", cmap, 4 + 8 * k)
    if (platform, encoding) != (3, 1):
        continue
    sub = cmap[offset:]
    n = struct.unpack_from(">H", sub, 6)[0] // 2
    for s in range(n):
        end = struct.unpack_from(">H", sub, 14 + 2 * s)[0]
        start = struct.unpack_from(">H", sub, 16 + 2 * n + 2 * s)[0]
        delta = struct.unpack_from(">H", sub, 16 + 4 * n + 2 * s)[0]
        at = 16 + 6 * n + 2 * s
        off = struct.unpack_from(">H", sub, at)[0]
        for code in range(start, end + 1):
            if not any(a <= code <= b for a, b in RANGES):
                continue
            if off == 0:
                gid = (code + delta) & 0xFFFF
            else:
                gid = struct.unpack_from(">H", sub, at + off + 2 * (code - start))[0]
                gid = (gid + delta) & 0xFFFF if gid else 0
            if gid:
                chars[code] = gid

head = bytearray(tables[b"head"])
long_loca = struct.unpack_from(">h", head, 50)[0]
loca, glyf = tables[b"loca"], tables[b"glyf"]


def offset_of(g):
    return struct.unpack_from(">I", loca, 4 * g)[0] if long_loca else struct.unpack_from(">H", loca, 2 * g)[0] * 2


def parts(glyph):
    """Posiciones de los índices de los componentes."""
    at = 10
    while True:
        flags = struct.unpack_from(">H", glyph, at)[0]
        yield at + 2
        at += 4 + (4 if flags & 1 else 2)
        at += 2 if flags & 8 else 4 if flags & 0x40 else 8 if flags & 0x80 else 0
        if not flags & 0x20:
            return


def stripped(glyph):
    if not glyph:
        return b""
    contours = struct.unpack_from(">h", glyph, 0)[0]
    if contours >= 0:
        at = 10 + 2 * contours
        length = struct.unpack_from(">H", glyph, at)[0]
        return glyph[:at] + b"\0\0" + glyph[at + 2 + length:]
    out = bytearray(glyph)
    end, at = 10, 10
    while True:
        flags = struct.unpack_from(">H", out, at)[0]
        size = 4 + (4 if flags & 1 else 2)
        size += 2 if flags & 8 else 4 if flags & 0x40 else 8 if flags & 0x80 else 0
        struct.pack_into(">H", out, at, flags & ~0x100)
        at += size
        if not flags & 0x20:
            return bytes(out[:at])


keep = [0]
new_of = {0: 0}
for gid in sorted(set(chars.values())):
    new_of[gid] = len(keep)
    keep.append(gid)
i = 0
while i < len(keep):
    glyph = glyf[offset_of(keep[i]):offset_of(keep[i] + 1)]
    if glyph and struct.unpack_from(">h", glyph, 0)[0] < 0:
        for at in parts(glyph):
            part = struct.unpack_from(">H", glyph, at)[0]
            if part not in new_of:
                new_of[part] = len(keep)
                keep.append(part)
    i += 1

new_glyf, offsets = bytearray(), [0]
for gid in keep:
    glyph = bytearray(stripped(glyf[offset_of(gid):offset_of(gid + 1)]))
    if glyph and struct.unpack_from(">h", glyph, 0)[0] < 0:
        for at in parts(glyph):
            struct.pack_into(">H", glyph, at, new_of[struct.unpack_from(">H", glyph, at)[0]])
    if len(glyph) % 2:
        glyph.append(0)
    new_glyf += glyph
    offsets.append(len(new_glyf))

metrics = struct.unpack_from(">H", tables[b"hhea"], 34)[0]
hmtx = bytearray()
for gid in keep:
    k = min(gid, metrics - 1)
    hmtx += tables[b"hmtx"][4 * k:4 * k + 2] + b"\0\0"

codes = sorted(chars)
segments = []
for code in codes:
    new = new_of[chars[code]]
    if segments and code == segments[-1][1] + 1 and new - code == segments[-1][2]:
        segments[-1][1] = code
    else:
        segments.append([code, code, new - code])
segments.append([0xFFFF, 0xFFFF, 1])
n = len(segments)
sub = struct.pack(">HHHHHHH", 4, 16 + 8 * n, 0, 2 * n, 0, 0, 0)
sub += b"".join(struct.pack(">H", s[1]) for s in segments) + b"\0\0"
sub += b"".join(struct.pack(">H", s[0]) for s in segments)
sub += b"".join(struct.pack(">H", s[2] & 0xFFFF) for s in segments)
sub += b"\0\0" * n
new_cmap = struct.pack(">HHHHI", 0, 1, 3, 1, 12) + sub

struct.pack_into(">h", head, 50, 1)
maxp = bytearray(tables[b"maxp"])
struct.pack_into(">H", maxp, 4, len(keep))
hhea = bytearray(tables[b"hhea"])
struct.pack_into(">H", hhea, 34, len(keep))
out_tables = {
    b"cmap": new_cmap, b"glyf": bytes(new_glyf), b"head": bytes(head), b"hhea": bytes(hhea),
    b"hmtx": bytes(hmtx), b"loca": struct.pack(f">{len(offsets)}I", *offsets), b"maxp": bytes(maxp),
    b"post": struct.pack(">I", 0x00030000) + tables[b"post"][4:32],
}
out = bytearray(struct.pack(">IHHHH", 0x00010000, len(out_tables), 0, 0, 0))
at = 12 + 16 * len(out_tables)
body = bytearray()
for tag, table in sorted(out_tables.items()):
    out += tag + struct.pack(">III", 0, at + len(body), len(table))
    body += table + bytes(-len(table) % 4)
open(sys.argv[2], "wb").write(out + body)
print(len(keep), "glifos,", len(out + body), "bytes")
