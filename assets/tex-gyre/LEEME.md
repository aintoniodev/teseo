# Recortes de TeX Gyre

Sustituyen a Times (TeX Gyre Termes) y a las letras estrechas (TeX Gyre Heros
Condensed) cuando el PDF no incrusta la fuente, y ponen la negrita de Helvetica
y Arial (TeX Gyre Heros Bold). TeX Gyre es obra de B. Jackowski
y J. M. Nowacki (GUST), sobre las fuentes de URW++.

**Licencia:** GUST Font License 1.0, que es la LaTeX Project Public License 1.3c
o posterior (`LICENCIA.txt`; texto de la LPPL en
<https://www.latex-project.org/lppl.txt>).

**Son obras modificadas** y por eso llevan otro nombre. `recortar.py` deja solo
los caracteres de las fuentes sin incrustar, reescribe cada glifo con sus
contornos (sin indicaciones de ajuste ni subrutinas), quita las tablas que
Teseo no lee y comprime el resultado con zlib.

Originales, de <https://mirrors.ctan.org/fonts/tex-gyre/opentype/>:

| Recorte | Original | SHA-256 del original |
|---|---|---|
| `TeseoTermes-Regular` | `texgyretermes-regular.otf` | `cc3fe7c707b81428d23d54df3eadd9228a2bf6a4d43125d94df56f5f63134659` |
| `TeseoTermes-Bold` | `texgyretermes-bold.otf` | `2fb3e952065fa153c7e4e64e04b98b9d79225739b6025aa3f0f0782d299ff61e` |
| `TeseoTermes-Italic` | `texgyretermes-italic.otf` | `6dd103a1672e50568cd2f8a706ccd48443d44d7d073a59d2286f4e6f746575d6` |
| `TeseoTermes-BoldItalic` | `texgyretermes-bolditalic.otf` | `1bf6af99cb0e26c12951317032d79b96ae009551e59ccf02a5b24f325ecfec87` |
| `TeseoCondensed-Regular` | `texgyreheroscn-regular.otf` | `1ecf653e4245d8e95e913fa43e3cf7cc8f25e2ff03ba16df7db1a9e83a401a7a` |
| `TeseoCondensed-Bold` | `texgyreheroscn-bold.otf` | `ba3b1a5915994b4186d0debe81ed0a45f482fde1750a7bc59b4649f505e4c627` |
| `TeseoSans-Bold` | `texgyreheros-bold.otf` | `b170162835f4efc288886dd4231406dc47e19b614cf4416836635599d44a7d60` |
