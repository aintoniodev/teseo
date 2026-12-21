# Teseo

Lector de PDF escrito en Rust para sobrevivir a los monstruos de [pdf-arena](https://github.com/devruso-php-caca/pdf-arena).

En construcción. El [encargo](docs/encargo.md) dice qué tiene que cumplir y la [arquitectura](docs/arquitectura.md), cómo se reparte el trabajo.

La fuente incluida es Liberation Sans 2.1.5 (`assets/liberation-sans/LiberationSans-Regular.ttf`), con licencia SIL Open Font License 1.1 (`assets/liberation-sans/LICENSE`).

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

- **Ovillo:** el modelo de cobertura por agujas al azar, `1 − exp(−área)`, y la ganancia de 1,1 salen de `ref_ovillo` en `medir/referencia.py` de pdf-arena (`src/render/fast/density.rs`, `src/render/fast/ovillo.rs`). Es propio el reparto con DDA, la suma en enteros, las familias de dirección y el barrido exacto.
- **Babel:** el modelo de color sale de `ref_babel` en `medir/referencia.py` de pdf-arena (`src/render/fast/nest/eval.rs`): 16 muestras por píxel en `((i + 0,5)/4, (j + 0,5)/4)`, cada una baja de nivel mientras el píxel mida 0,6 celdas o menos y, al parar, toma el color medio de la celda de ese nivel y variante. Es propio el cálculo de ese color medio por áreas, de dentro afuera, desde el contenido de cada celda (`model.rs`), la bajada por bloques de píxeles y el pintado como relleno de cualquier trazado dentro del camino general por bandas.
- **Adobe Glyph List:** un extracto de los nombres de glifo en `src/fonts/encoding.rs` y `src/text/unicode.rs`, con su aviso en la cabecera de cada tabla (BSD de 3 cláusulas); ver `NOTICE`.
- **Liberation Sans 2.1.5:** SIL Open Font License 1.1; ver `NOTICE` y `assets/liberation-sans/LICENSE`.
- **Pliego:** `pliego/motor` es un port de papero-engine (© 2026 Josh Puckett, licencia MIT, commit 1092297); ver `NOTICE`. Son propios el remuestreo, el reparto en hilos, el codificador JPEG, el escritor de PDF y el informe.
