"""Genera las tablas código -> Unicode de src/fonts/predefined.rs con los códecs de Python.

Cada tabla es, por byte guía y byte de cola, un u16 en orden de red (0: sin carácter),
comprimida con zlib. Uso: python3 assets/cmaps/generar.py (desde la raíz).
"""
import zlib

TABLES = {"sjis": ("cp932", 0x81, 0xFC), "gbk": ("gbk", 0x81, 0xFE),
          "big5": ("cp950", 0x81, 0xFE), "uhc": ("cp949", 0x81, 0xFE)}

for name, (codec, first, last) in TABLES.items():
    out = bytearray()
    for lead in range(first, last + 1):
        for trail in range(0x40, 0xFF):
            try:
                text = bytes([lead, trail]).decode(codec)
                code = ord(text) if len(text) == 1 and ord(text) <= 0xFFFF else 0
            except UnicodeDecodeError:
                code = 0
            out += code.to_bytes(2, "big")
    packed = zlib.compress(bytes(out), 9)
    open(f"assets/cmaps/{name}.bin", "wb").write(packed)
    print(name, len(out), len(packed))
