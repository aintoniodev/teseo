# Rivales en el Mac de desarrollo

Medidos el 17 de diciembre de 2026 con el arnés de la arena (`medir/arena.py medir`) y la semilla publicada, 860008013. Cada prueba se hizo una vez, en un proceso nuevo, y las pruebas fueron de una en una.

Equipo: Apple M5, 10 núcleos, 16 GB. El de la arena es un M1 Pro, así que estos tiempos son menores que los publicados.

La tabla da el mejor rival que la arena acepta como correcto. La meta es una décima parte (ADR 0006).

| Prueba | Mejor rival correcto | Tiempo | Meta |
| --- | --- | --- | --- |
| `fractal` | Ninguno | | 10 s |
| `gigapixel` | El Puntillista 4 | 13,35 s | 1,33 s |
| `abismo` | PDFKit | 5,45 s | 0,55 s |
| `malla` | PDFium 8206 | 3,41 s | 0,34 s |
| `infinito`, página 1 | PDFium 8206 | 1,46 s | 0,15 s |
| `infinito`, página 982.335 | MuPDF 1.28.7 | 142,3 s | 14,2 s |
| `infinito`, página 999.999 | MuPDF 1.28.7 | 145,7 s | 14,6 s |
| `babel` | Ghostscript 10.08.1 | 10 ms | 1 ms |
| `babel`, zoom × 10^20 | Ninguno | | 10 s |
| `oraculo` | El Puntillista 4 | 18,78 s | 1,88 s |
| `guiones` | Ghostscript 10.08.1 | 0,10 s | 10 ms |
| `ovillo` | Poppler 26.09.0 | 1,72 s | 0,17 s |

## Qué significa «correcto» para la arena

La norma permite pintar entero cualquier píxel que una figura toque. Por eso la arena da por buenos a Ghostscript, Poppler y Xpdf cuando pintan `ovillo` como un disco macizo y `guiones` como líneas continuas. Teseo no usa esa regla: pinta la cobertura real (ADR 0003). En esas dos pruebas la meta sale de un rival que hace menos trabajo, y se mantiene.

## Diferencia de los rivales con las referencias de la arena

Calculada con `teseo-verify`. Nuestra tolerancia es media ≤ 1 y p99 ≤ 8.

| Imagen | Media | p99 |
| --- | --- | --- |
| MuPDF, `ovillo` | 7,1 | 50 |
| Poppler, `ovillo` | 96,5 | 223 |
| MuPDF, `oraculo` | 3,6 | 142 |
| Ghostscript, `babel` | 17,3 | 104 |
| Ghostscript, `guiones` | 53,6 | 216 |

- La referencia de `oraculo` toma un solo punto por píxel, en su centro. Para compararla con el modo exacto hay que pedir una muestra por píxel.
- La referencia de `ovillo` es una estimación estadística de la cobertura, no la cobertura de las agujas reales. La referencia de Teseo para `ovillo` es su modo exacto.

## Sin medir

pdf.js y SumatraPDF no están instalados. En los resultados publicados nunca son el mejor rival correcto, salvo SumatraPDF en `oraculo`, que usa el motor de MuPDF y tarda lo mismo con un margen del 2 %. Poppler es la versión de Homebrew, no la 24.04 que midió la arena.
