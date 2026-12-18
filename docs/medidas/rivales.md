# Rivales en el Mac de desarrollo

Equipo: Apple M5, 10 núcleos, 16 GB. El de la arena es un M1 Pro.

Medidos el 17 de diciembre de 2026 con la semilla publicada, 860008013, en un proceso nuevo por prueba. El Mac tenía otros procesos del usuario (carga media 20-30), así que cada tiempo es el mínimo de cuatro tomas. Por eso también se tiene en cuenta el tiempo publicado por la arena: el mejor rival es el más rápido de los dos sitios.

La meta es una décima parte del mejor rival que la arena acepta como correcto (ADR 0006 y 0008).

| Prueba | Mejor rival | Aquí | Arena (M1 Pro) | Meta |
| --- | --- | --- | --- | --- |
| `fractal` | kret-pdf-engine | 18,7 ms | 26,5 ms | 1,9 ms |
| `gigapixel` | kret-pdf-engine | 4,39 s | 3,03 s | 0,30 s |
| `abismo` | kret-pdf-engine | 0,654 s | 0,615 s | 62 ms |
| `malla` | Quijote | 0,383 s | 0,38 s | 38 ms |
| `infinito`, página 1 | kret-pdf-engine | 14,5 ms | 22,9 ms | 1,4 ms |
| `infinito`, página 982.335 | LaminaPDF | | 0,134 s | 13 ms |
| `infinito`, página 999.999 | LaminaPDF | | 0,127 s | 13 ms |
| `babel` | Quijote | 2,9 ms | 3,6 ms | 0,29 ms |
| `babel`, zoom × 10^20 | kret-pdf-engine | 18,9 ms | 24,7 ms | 1,9 ms |
| `oraculo` | kret-pdf-engine | 41,3 ms | 69,6 ms | 4,1 ms |
| `guiones` | Quijote | 1,96 ms | 2,7 ms | 0,20 ms |
| `ovillo` | kret-pdf-engine | 82,9 ms | 90 ms | 8,3 ms |

LaminaPDF no está compilado aquí (pide cmake). En las páginas hondas de `infinito` su tiempo publicado es el mejor; kret-pdf-engine tarda aquí 208 y 239 ms.

## Los rivales frente a nuestra tolerancia

Diferencia sobre 255 con el modo exacto de Teseo (64 muestras, media de dos semillas). En `gigapixel`, `babel`, `guiones`, `oraculo` y `ovillo`, con las referencias de la arena: la sección siguiente dice cuánto se alejan de la verdad. Nuestra tolerancia es media ≤ 1 y p99 ≤ 8.

| Prueba | kret-pdf-engine | Quijote |
| --- | --- | --- |
| `gigapixel` | 0,07 / 1 | 0,07 / 1 |
| `babel` | 0,05 / 0 | 0 / 0 |
| `babel`, zoom | 0,07 / 0 | 0 / 0 |
| `guiones` | 0,00 / 0 | 0,00 / 0 |
| `oraculo` | 0,04 / 0 | 0,02 / 0 |
| `ovillo` | 0,61 / 6 | 0,61 / 6 |
| `malla` | 0,73 / 22 | 2,06 / 22,5 |
| `infinito`, página 1 | 2,64 / 22,5 | 3,36 / 28 |
| `infinito`, página 982.335 | 3,17 / 25 | 3,76 / 29 |
| `infinito`, página 999.999 | 2,98 / 29 | 2,89 / 28,5 |
| `abismo` | 7,50 / 34,5 | 3,61 / 15,5 |

- En `infinito` la diferencia está en el detalle fino del fractal. Con un filtro de caja de 4 píxeles baja a 1,1 de media: los dos rivales reparten bien la tinta, pero no dibujan el detalle de cada píxel.
- En `abismo` los dos salen más claros, en todos los canales y en toda la página: +4,5 kret-pdf-engine, +2 Quijote. Es el error de *conflation* al componer una tras otra las coberturas de figuras que se tocan. El modo exacto a 64 muestras tiene aquí un ruido propio de 3,6 de media entre semillas, así que la cifra de Quijote está en el límite de lo que se puede medir.
- `fractal` a 1000 px, frente al dibujo estricto de Teseo: kret-pdf-engine 3,58 / 13 y Quijote 2,11 / 8. Entre ellos, los dos rivales difieren 3,3 de media (p99 11).
- En `fractal` e `infinito` Teseo aproxima como la arena acepta, sin alejarse más que el rival más fiel (ADR 0009).

## Error real, sin el ruido de la referencia

El modo exacto tiene ruido propio, y las referencias de la arena son también aproximaciones. Para separar las dos cosas, el error real de una imagen r se estima con dos pasadas exactas de semillas independientes, x e y: rms = √media((r−x)(r−y)). El ruido de x y el de y no se correlacionan, así que se cancela. Es el «error propio rms» de `sesgo`.

| Prueba | Teseo | kret-pdf-engine | Quijote | Referencia de la arena |
| --- | --- | --- | --- | --- |
| `babel` | 3,95 (rama de mosaicos) | 4,01 | 3,95 | 3,95 |
| `babel`, zoom | 3,81 (rama de mosaicos) | 4,15 | 3,81 | 3,81 |
| `ovillo` | 3,59 | 13,2 | 13,2 | 13,3 |
| `guiones` | 0 | 2,04 | 2,04 | 2,04 |
| `malla` | 1,66 | 4,79 | 5,29 | |
| `abismo` | 4,03 | 10,65 | 5,81 | |
| `infinito`, página 1 | 2,37 | 9,0 | 9,6 | |
| `infinito`, página 982.335 | 2,53 | 10,0 | 10,7 | |
| `infinito`, página 999.999 | 2,09 | 9,4 | 9,7 | |

- `babel`: la referencia de la arena toma 4×4 puntos por píxel y el color medio de las casillas menores de 0,6 celdas. Quijote la copia byte a byte y kret-pdf-engine casi. En los bordes de las casillas del tamaño de un píxel falta el área cubierta: Teseo a 4000 px, reducido 4× por caja, queda a 0,54 del modo exacto. El modo exacto tiene razón, y coincidir con la referencia no basta.
- `ovillo`: la referencia, kret-pdf-engine y Quijote salen 5,6 más claros en toda la envolvente, porque estiman el solapamiento con un modelo estadístico (`1-exp(-área)`). Teseo dibuja la geometría real: sesgo −0,09.
- `guiones`: nadie tiene sesgo; la diferencia está en el detalle de cada píxel.
- El camino rápido de Teseo en `abismo` sale 2,2 más claro que el modo exacto: la misma *conflation* que los rivales, en menor grado. Está en arreglo.

## Qué significa «correcto» para la arena

La arena juzga a ojo. La norma permite pintar entero cualquier píxel que una figura toque, y la arena acepta los dibujos aproximados de los rivales nuevos. Teseo no usa esa regla: pinta la cobertura real con la tolerancia del ADR 0003.
