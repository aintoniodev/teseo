# Teseo

Lector de PDF escrito en Rust para sobrevivir a los monstruos de [pdf-arena](https://github.com/devruso-php-caca/pdf-arena).

En construcción. El [encargo](docs/encargo.md) dice qué tiene que cumplir y la [arquitectura](docs/arquitectura.md), cómo se reparte el trabajo.

La fuente incluida es Liberation Sans 2.1.5 (`assets/liberation-sans/LiberationSans-Regular.ttf`), con licencia SIL Open Font License 1.1 (`assets/liberation-sans/LICENSE`). Para las fuentes sin incrustar con remates, las estrechas y la negrita de Helvetica y Arial hay además recortes de TeX Gyre (`assets/tex-gyre/LEEME.md`).

## Visor

`teseo-visor` es un visor con ventana (macOS, Linux y Windows) en un crate
aparte, `visor/`, que usa `winit`, `softbuffer` y `rfd` (ADR 0013); el paquete
`teseo` sigue sin dependencias.

```
cargo run --release -p teseo-visor -- archivo.pdf
```

También se abre arrastrando el archivo a la ventana o con Cmd/Ctrl+O. Rueda,
panel táctil y flechas desplazan; AvPág/RePág, Inicio y Fin saltan; pellizco,
Cmd/Ctrl + rueda y Cmd/Ctrl +/−/0 hacen zoom en el cursor; Cmd/Ctrl+G o
escribir un número lleva a una página. Para medir sin ventana:
`teseo-visor --bench archivo.pdf` y `teseo-visor --shot salida.ppm archivo.pdf
--page N --zoom X`.

## Pliego

`pliego` restaura escaneos: endereza la página, corrige la perspectiva de una
foto, suaviza sombras e iguala márgenes, y devuelve un PDF. Es un port de
[papero-engine](https://github.com/joshpuckett/papero-engine) con lectura y
escritura de PDF, en un workspace aparte, `pliego/` (ADR 0015); el paquete
`teseo` no cambia.

```
cargo run --release --manifest-path pliego/Cargo.toml -- escaneo.pdf -o limpio.pdf --informe antes-despues.html
```

La entrada puede ser PDF, JPEG o PPM. `pliego --ayuda` lista los ajustes;
las medidas frente al original están en `pliego/motor/NOTAS.md`.

## Procedencia

Código propio, sin dependencias. Lo que se tomó de fuera:

- **Ovillo:** la idea de juntar las agujas por líneas de muestreo, con la unión de los intervalos de cada línea, es la de `cobertura_agujas` en `medir/referencia.py` de pdf-arena, la referencia con la que la arena juzga el ovillo desde el 22 de diciembre de 2026. Es propio el reparto de cada aguja a las líneas que la cruzan según su orientación, los mapas de bits por banda, la combinación de las dos familias y las baldosas de 8×8 muestras para los demás lazos (`src/render/fast/density/`).
- **Guiones:** el tono de cada píxel por la franja que contiene su centro, sin suavizar entre franjas, y la composición de las familias en orden, `im·(1 − d) + d·color`, salen de `ref_guiones` en `medir/referencia.py` de pdf-arena (`src/render/fast/hatch/center.rs`). Es propio el recorrido por filas en tramos de un solo color y el tono de los guiones más finos que el píxel fuera de todo modelo (`src/render/fast/stroke.rs`).
- **Babel:** cuándo se deja de bajar de nivel (el píxel pasa de 6 celdas de lado) y el color medio que se toma a partir de ahí siguen `ref_babel` en `medir/referencia.py` de pdf-arena (`src/render/fast/nest/`). Es propio el resto: la media de cada píxel se integra por áreas, con una tabla periódica (`leaf.rs`), recortando la huella contra la celda (`area.rs`) o sumando filas de una textura de la celda (`raster.rs`), en vez de tomar muestras, y el color medio de cada celda se calcula desde su contenido (`model.rs`). La idea de la textura de celda con un número entero de téxeles es la de Galgo y PDFinitivo.
- **Fractal e infinito:** el orden de la composición (cada nivel sobre texturas con la media del anterior, de abajo arriba, sin guardar su varianza) sigue `_fractal_grupo` en `medir/referencia.py` de pdf-arena (`src/render/fast/memo/pyramid/`). Las fórmulas de mezcla son las de ISO 32000 y son propios la pirámide, las muestras por píxel y el reparto de la página en tramos.
- **Adobe Glyph List:** un extracto de los nombres de glifo en `src/fonts/encoding.rs` y `src/text/unicode.rs`, con su aviso en la cabecera de cada tabla (BSD de 3 cláusulas); ver `NOTICE`.
- **Liberation Sans 2.1.5:** SIL Open Font License 1.1; ver `NOTICE` y `assets/liberation-sans/LICENSE`.
- **TeX Gyre Termes, Heros Condensed y Heros Bold:** recortes para las fuentes sin incrustar con remates, estrechas y la negrita de Helvetica y Arial, GUST Font License; ver `NOTICE` y `assets/tex-gyre/LEEME.md`.
- **Pliego:** `pliego/motor` es un port de papero-engine (© 2026 Josh Puckett, licencia MIT, commit 1092297); ver `NOTICE`. Son propios el remuestreo, el reparto en hilos, el codificador JPEG, el escritor de PDF y el informe.

## Licencia

[MIT + NO CLAUDE (MITNC-1.0)](LICENSE): los permisos de la MIT para todos, salvo Anthropic, PBC y sus filiales. El código es público, pero la licencia no es de código abierto según la OSI. Lo tomado de terceros conserva su licencia; ver `NOTICE`.
