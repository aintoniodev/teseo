"""Recorta las TeX Gyre (OpenType con CFF) a los caracteres de `liberation-serif`.

Cada glifo se reescribe solo con sus contornos (sin indicaciones de ajuste ni
subrutinas) y quedan las tablas que lee Teseo: `CFF `, cmap, head, hhea, hmtx y
maxp. El resultado se comprime con zlib. Es una versión modificada y por eso
lleva otro nombre (GUST Font License, ver `LICENCIA.txt` y `LEEME.md`).

Uso: python3 -I recortar.py CARPETA_CON_LOS_ORIGINALES
"""
import os
import struct
import sys
import zlib

RANGES = [(0x20, 0x7E), (0xA0, 0x17F), (0x192, 0x192), (0x2C6, 0x2DD), (0x384, 0x3CE),
          (0x401, 0x45F), (0x490, 0x491), (0x2010, 0x2044), (0x20AC, 0x20AC),
          (0x2122, 0x2126), (0x2190, 0x2195), (0x2202, 0x222B), (0x2248, 0x2265),
          (0x25A0, 0x25CF), (0xFB01, 0xFB02)]
FACES = [("texgyretermes-regular", "TeseoTermes-Regular"),
         ("texgyretermes-bold", "TeseoTermes-Bold"),
         ("texgyretermes-italic", "TeseoTermes-Italic"),
         ("texgyretermes-bolditalic", "TeseoTermes-BoldItalic"),
         ("texgyreheroscn-regular", "TeseoCondensed-Regular"),
         ("texgyreheroscn-bold", "TeseoCondensed-Bold"),
         ("texgyreheros-bold", "TeseoSans-Bold")]


def u16(data, at):
    return struct.unpack_from(">H", data, at)[0]


def u32(data, at):
    return struct.unpack_from(">I", data, at)[0]


def tables_of(data):
    tables = {}
    for k in range(u16(data, 4)):
        at = 12 + 16 * k
        tables[data[at:at + 4]] = data[u32(data, at + 8):u32(data, at + 8) + u32(data, at + 12)]
    return tables


def read_cmap(cmap):
    """Carácter a glifo de la subtabla (3,1), formato 4, dentro de `RANGES`."""
    chars = {}
    for k in range(u16(cmap, 2)):
        platform, encoding, offset = struct.unpack_from(">HHI", cmap, 4 + 8 * k)
        if (platform, encoding) != (3, 1):
            continue
        sub = cmap[offset:]
        n = u16(sub, 6) // 2
        for s in range(n):
            end, start = u16(sub, 14 + 2 * s), u16(sub, 16 + 2 * n + 2 * s)
            delta, at = u16(sub, 16 + 4 * n + 2 * s), 16 + 6 * n + 2 * s
            off = u16(sub, at)
            for code in range(start, min(end, 0xFFFE) + 1):
                if not any(a <= code <= b for a, b in RANGES):
                    continue
                if off == 0:
                    gid = (code + delta) & 0xFFFF
                else:
                    gid = u16(sub, at + off + 2 * (code - start))
                    gid = (gid + delta) & 0xFFFF if gid else 0
                if gid:
                    chars[code] = gid
    return chars


def read_index(data, pos):
    count = u16(data, pos)
    if count == 0:
        return [], pos + 2
    size = data[pos + 2]
    offsets = [int.from_bytes(data[pos + 3 + i * size:pos + 3 + (i + 1) * size], "big")
               for i in range(count + 1)]
    base = pos + 3 + (count + 1) * size - 1
    return [data[base + offsets[i]:base + offsets[i + 1]] for i in range(count)], base + offsets[-1]


def read_dict(data):
    out, operands, pos = {}, [], 0
    while pos < len(data):
        b0 = data[pos]
        pos += 1
        if b0 <= 21:
            key = b0
            if b0 == 12:
                key = 0x0C00 | data[pos]
                pos += 1
            out[key], operands = operands, []
        elif b0 == 28:
            operands.append(struct.unpack_from(">h", data, pos)[0])
            pos += 2
        elif b0 == 29:
            operands.append(struct.unpack_from(">i", data, pos)[0])
            pos += 4
        elif b0 == 30:
            while data[pos] & 0x0F != 0x0F and data[pos] >> 4 != 0x0F:
                pos += 1
            pos += 1
            operands.append(None)
        elif b0 < 247:
            operands.append(b0 - 139)
        elif b0 < 251:
            operands.append((b0 - 247) * 256 + data[pos] + 108)
            pos += 1
        else:
            operands.append(-(b0 - 251) * 256 - data[pos] - 108)
            pos += 1
    return out


def read_charset(data, at, count):
    sids = [0]
    form = data[at]
    pos = at + 1
    while len(sids) < count:
        first = u16(data, pos)
        left = 0 if form == 0 else data[pos + 2] if form == 1 else u16(data, pos + 2)
        pos += 2 + form
        sids += range(first, first + left + 1)
    return sids[:count]


class Glyph:
    """Ejecuta un charstring Type 2 y guarda sus contornos en absoluto."""

    def __init__(self, global_subrs, local_subrs):
        self.subrs = {10: local_subrs, 29: global_subrs}
        self.stack, self.path, self.x, self.y = [], [], 0, 0
        self.stems, self.width_seen, self.done = 0, False, False

    def width(self, extra):
        if not self.width_seen and extra:
            self.stack.pop(0)
        self.width_seen = True

    def move(self, dx, dy):
        self.x, self.y = self.x + dx, self.y + dy
        self.path.append(("M", self.x, self.y))

    def line(self, dx, dy):
        self.x, self.y = self.x + dx, self.y + dy
        self.path.append(("L", self.x, self.y))

    def curve(self, a, b, c, d, e, f):
        x1, y1 = self.x + a, self.y + b
        x2, y2 = x1 + c, y1 + d
        self.x, self.y = x2 + e, y2 + f
        self.path.append(("C", x1, y1, x2, y2, self.x, self.y))

    def run(self, code):
        at = 0
        while at < len(code) and not self.done:
            b0 = code[at]
            at += 1
            if b0 == 28:
                self.stack.append(struct.unpack_from(">h", code, at)[0])
                at += 2
            elif b0 == 255:
                value = struct.unpack_from(">i", code, at)[0] / 65536
                self.stack.append(int(value) if value == int(value) else value)
                at += 4
            elif b0 >= 251:
                self.stack.append(-(b0 - 251) * 256 - code[at] - 108)
                at += 1
            elif b0 >= 247:
                self.stack.append((b0 - 247) * 256 + code[at] + 108)
                at += 1
            elif b0 >= 32:
                self.stack.append(b0 - 139)
            elif b0 in (10, 29):
                subrs = self.subrs[b0]
                bias = 107 if len(subrs) < 1240 else 1131 if len(subrs) < 33900 else 32768
                self.run(subrs[self.stack.pop() + bias])
            elif b0 == 11:
                return
            elif b0 in (19, 20):
                self.width(len(self.stack) % 2 == 1)
                self.stems += len(self.stack) // 2
                self.stack = []
                at += (self.stems + 7) // 8
            else:
                if b0 == 12:
                    b0 = 0x0C00 | code[at]
                    at += 1
                self.operator(b0)
                self.stack = []

    def operator(self, op):
        s = self.stack
        if op in (1, 3, 18, 23):
            self.width(len(s) % 2 == 1)
            self.stems += len(self.stack) // 2
        elif op == 21:
            self.width(len(s) > 2)
            self.move(s[0], s[1])
        elif op in (22, 4):
            self.width(len(s) > 1)
            self.move(s[0], 0) if op == 22 else self.move(0, s[0])
        elif op == 14:
            self.width(len(s) in (1, 5))
            assert len(s) < 4, "seac sin admitir"
            self.done = True
        elif op == 5:
            for i in range(0, len(s), 2):
                self.line(*s[i:i + 2])
        elif op in (6, 7):
            for i, d in enumerate(s):
                self.line(d, 0) if (i % 2 == 0) == (op == 6) else self.line(0, d)
        elif op in (8, 24, 25):
            self.mixed(op, s)
        elif op in (26, 27):
            first = s.pop(0) if len(s) % 4 else 0
            for i in range(0, len(s), 4):
                a, b, c, d = s[i:i + 4]
                if op == 26:
                    self.curve(first, a, b, c, 0, d)
                else:
                    self.curve(a, first, b, c, d, 0)
                first = 0
        elif op in (30, 31):
            self.bent(s, op == 31)
        elif op in (0x0C22, 0x0C23, 0x0C24, 0x0C25):
            self.flex(op, s)
        else:
            raise ValueError("operador Type 2 %d" % op)

    def mixed(self, op, s):
        if op == 25:
            for i in range(0, len(s) - 6, 2):
                self.line(*s[i:i + 2])
            self.curve(*s[-6:])
            return
        end = len(s) - (2 if op == 24 else 0)
        for i in range(0, end, 6):
            self.curve(*s[i:i + 6])
        if op == 24:
            self.line(*s[-2:])

    def bent(self, s, horizontal):
        i = 0
        while len(s) - i >= 4:
            a, b, c, d = s[i:i + 4]
            last = s[i + 4] if len(s) - i == 5 else 0
            if horizontal:
                self.curve(a, 0, b, c, last, d)
            else:
                self.curve(0, a, b, c, d, last)
            horizontal = not horizontal
            i += 4

    def flex(self, op, s):
        if op == 0x0C23:
            self.curve(*s[0:6])
            self.curve(*s[6:12])
        elif op == 0x0C22:
            a, b, c, d, e, f, g = s
            self.curve(a, 0, b, c, d, 0)
            self.curve(e, 0, f, -c, g, 0)
        elif op == 0x0C24:
            a, b, c, d, e, f, g, h, i = s
            self.curve(a, b, c, d, e, 0)
            self.curve(f, 0, g, h, i, -(b + d + h))
        else:
            dx, dy = sum(s[0:10:2]), sum(s[1:10:2])
            self.curve(*s[0:6])
            last = (s[10], -dy) if abs(dx) > abs(dy) else (-dx, s[10])
            self.curve(*s[6:10], *last)


def number(v):
    if v != int(v):
        return b"\xff" + struct.pack(">i", round(v * 65536))
    v = int(v)
    if -107 <= v <= 107:
        return bytes([v + 139])
    if 108 <= v <= 1131:
        return bytes([247 + (v - 108) // 256, (v - 108) % 256])
    if -1131 <= v <= -108:
        return bytes([251 + (-v - 108) // 256, (-v - 108) % 256])
    return b"\x1c" + struct.pack(">h", v)


def encode(path):
    """Charstring con los operadores cortos: astas, barras y tandas."""
    out, x, y = bytearray(), 0, 0
    pending, op = [], None

    def flush():
        nonlocal op
        if op is not None:
            for v in pending:
                out.extend(number(v))
            out.append(op)
        pending.clear()
        op = None

    def add(new_op, values, joins):
        nonlocal op
        if op is None or not joins or len(pending) + len(values) > 40:
            flush()
            op = new_op
        pending.extend(values)

    for segment in path:
        if segment[0] == "M":
            dx, dy = segment[1] - x, segment[2] - y
            flush()
            if dy == 0:
                add(22, [dx], False)
            elif dx == 0:
                add(4, [dy], False)
            else:
                add(21, [dx, dy], False)
            flush()
        elif segment[0] == "L":
            dx, dy = segment[1] - x, segment[2] - y
            if dx == 0 or dy == 0:
                horizontal = dy == 0
                # La tanda 6/7 alterna: solo se une si toca el otro sentido.
                joins = op in (6, 7) and ((op == 6) == (len(pending) % 2 == 0)) == horizontal
                add(6 if horizontal else 7, [dx if horizontal else dy], joins)
            else:
                add(5, [dx, dy], op == 5)
        else:
            x1, y1, x2, y2, x3, y3 = segment[1:]
            d = [x1 - x, y1 - y, x2 - x1, y2 - y1, x3 - x2, y3 - y2]
            if d[1] == 0 and d[4] == 0:
                flush()
                add(31, [d[0], d[2], d[3], d[5]], False)
            elif d[0] == 0 and d[5] == 0:
                flush()
                add(30, [d[1], d[2], d[3], d[4]], False)
            else:
                add(8, d, op == 8)
        x, y = segment[-2], segment[-1]
    flush()
    out.append(14)
    return bytes(out)


def index(items):
    if not items:
        return b"\0\0"
    offsets = [1]
    for item in items:
        offsets.append(offsets[-1] + len(item))
    size = (offsets[-1].bit_length() + 7) // 8
    head = struct.pack(">HB", len(items), size)
    return head + b"".join(o.to_bytes(size, "big") for o in offsets) + b"".join(items)


def cff_table(source, gids, name):
    """CFF con los glifos `gids` (en su orden nuevo) y sus nombres."""
    _, pos = read_index(source, source[2])
    tops, pos = read_index(source, pos)
    strings, pos = read_index(source, pos)
    global_subrs, _ = read_index(source, pos)
    top = read_dict(tops[0])
    charstrings, _ = read_index(source, top[17][0])
    size, offset = top[18]
    private = read_dict(source[offset:offset + size])
    local = read_index(source, offset + private[19][0])[0] if 19 in private else []
    sids = read_charset(source, top[15][0], len(charstrings))
    glyphs, names, charset = [], [], b"\0"
    for new, gid in enumerate(gids):
        glyph = Glyph(global_subrs, local)
        glyph.run(charstrings[gid])
        glyphs.append(encode(glyph.path))
        if new == 0:
            continue
        sid = sids[gid]
        if sid >= 391:
            names.append(strings[sid - 391])
            sid = 390 + len(names)
        charset += struct.pack(">H", sid)
    head = b"\x01\x00\x04\x02" + index([name.encode()])
    tail = index(names) + index([])
    fixed = lambda v: b"\x1d" + struct.pack(">i", v)
    top_length = len(index([fixed(0) + b"\x0f" + fixed(0) + b"\x11" + fixed(0) + fixed(0) + b"\x12"]))
    at_charset = len(head) + top_length + len(tail)
    at_glyphs = at_charset + len(charset)
    top_dict = (fixed(at_charset) + b"\x0f" + fixed(at_glyphs) + b"\x11"
                + fixed(0) + fixed(at_glyphs) + b"\x12")
    return head + index([top_dict]) + tail + charset + index(glyphs)


def cmap_table(chars):
    segments = []
    for code in sorted(chars):
        gid = chars[code]
        if segments and code == segments[-1][1] + 1 and gid - code == segments[-1][2]:
            segments[-1][1] = code
        else:
            segments.append([code, code, gid - code])
    segments.append([0xFFFF, 0xFFFF, 1])
    n = len(segments)
    sub = struct.pack(">HHHHHHH", 4, 16 + 8 * n, 0, 2 * n, 0, 0, 0)
    sub += b"".join(struct.pack(">H", s[1]) for s in segments) + b"\0\0"
    sub += b"".join(struct.pack(">H", s[0]) for s in segments)
    sub += b"".join(struct.pack(">H", s[2] & 0xFFFF) for s in segments)
    sub += b"\0\0" * n
    return struct.pack(">HHHHI", 0, 1, 3, 1, 12) + sub


def cut(data, name):
    tables = tables_of(data)
    chars = read_cmap(tables[b"cmap"])
    gids = [0] + sorted(set(chars.values()))
    new_of = {gid: new for new, gid in enumerate(gids)}
    metrics = u16(tables[b"hhea"], 34)
    hmtx = b"".join(tables[b"hmtx"][4 * min(g, metrics - 1):4 * min(g, metrics - 1) + 2] + b"\0\0"
                    for g in gids)
    hhea = bytearray(tables[b"hhea"])
    struct.pack_into(">H", hhea, 34, len(gids))
    out = {b"CFF ": cff_table(tables[b"CFF "], gids, name),
           b"cmap": cmap_table({c: new_of[g] for c, g in chars.items()}),
           b"head": tables[b"head"], b"hhea": bytes(hhea), b"hmtx": hmtx,
           b"maxp": struct.pack(">IH", 0x00005000, len(gids))}
    font = bytearray(struct.pack(">4sHHHH", b"OTTO", len(out), 0, 0, 0))
    at = 12 + 16 * len(out)
    body = bytearray()
    for tag, table in sorted(out.items()):
        font += tag + struct.pack(">III", 0, at + len(body), len(table))
        body += table + bytes(-len(table) % 4)
    return bytes(font + body), len(gids)


if __name__ == "__main__":
    here = os.path.dirname(os.path.abspath(__file__))
    for source, name in FACES:
        with open(os.path.join(sys.argv[1], source + ".otf"), "rb") as f:
            font, count = cut(f.read(), name)
        packed = zlib.compress(font, 9)
        with open(os.path.join(here, name + ".otf.z"), "wb") as f:
            f.write(packed)
        print(name, count, "glifos,", len(font), "bytes,", len(packed), "comprimidos")
