# `fractal` e `infinito`, con la tolerancia de la arena

En `fractal` e `infinito` ningún rival cumple nuestra tolerancia (ADR 0003), y la arena los acepta con errores de media 2 a 4 y p99 de 8 a 29. Con la tolerancia estricta, Teseo no puede ser diez veces más rápido en estas dos pruebas: el dibujo exacto de un fractal a 1000 px repite millones de formas de menos de un píxel.

En estas dos pruebas, y solo en ellas, el modo rápido puede aproximar como la arena acepta, por ejemplo guardando en caché cada forma pequeña ya dibujada a su tamaño en pantalla. La condición es que, página a página, no se aleje del dibujo estricto de Teseo (el que cumple ADR 0003) más que el rival más fiel, medido el 18 de diciembre de 2026:

| página | media ≤ | p99 ≤ |
|---|---:|---:|
| `fractal` a 1000 px | 2,1 | 8 |
| `fractal` a 250 px | 2,28 | 8 |
| `infinito` p1 | 2,64 | 23 |
| `infinito` p982335 | 3,17 | 25 |
| `infinito` p999999 | 2,68 | 27 |

Además, ningún canal puede tener un sesgo mayor que 1. La aproximación se activa por la estructura del PDF ya interpretado (ADR 0002), no por la prueba. Las otras diez pruebas siguen con la tolerancia estricta, y el modo exacto no cambia.
