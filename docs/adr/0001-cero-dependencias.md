# Cero dependencias

Teseo no usa ningún crate externo, ni siquiera de Rust puro. Escribimos nosotros el intérprete de PDF, el rasterizador, la descompresión de Flate y el reparto entre hilos, con la biblioteca estándar como única base. A cambio de más trabajo y más riesgo, controlamos la velocidad y la memoria de todo el recorrido, y no hay código ajeno que declarar en la arena.

## Opciones descartadas

- Crates pequeños de Rust puro para piezas genéricas. Era la opción más barata.
- Enlazar MuPDF, PDFium o zlib. Incumple «todo en Rust».

## Consecuencias

- Flate y el reparto entre hilos necesitan pruebas propias tan duras como las del rasterizador.
- `mmap` se declara a mano contra la biblioteca del sistema, dentro del módulo de `unsafe` (ADR 0004).
