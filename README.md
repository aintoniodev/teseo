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
