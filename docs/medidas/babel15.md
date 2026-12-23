# `babel`, decimoquinta vuelta: celdas con polígonos y curvas

Desde los gemelos, cada celda lleva en el mismo trazado que la torre un disco
(cuatro Bézier) y un triángulo. `nest` solo admitía rectángulos, y el camino
general acababa en «la escena expandida supera 50 millones de operaciones».

## Qué hace

- `shapes.rs`: rellenos de color o de mosaico con cualquier contorno, par-impar
  o no nulo. La celda se corta en franjas en cada vértice y cruce; las casillas
  que atraviesa un borde inclinado guardan sus trapecios (una caja y hasta dos
  rectas). El color medio es el área exacta de esos trapecios.
- Las curvas se aplanan con error menor que 1/160 de píxel al tamaño en que se
  ve cada mosaico (`scales.rs`), redondeado a potencias de dos y entre 8 y
  2048 px de celda.
- La geometría se calcula una vez y la comparten las celdas que la repiten.
- Un píxel cuya huella cabe en un trapecio no se integra: se rellena o baja al
  hijo, como con rectángulos.
- Las celdas de solo rectángulos siguen por el código de antes.

No se admite todavía: trazos que no sean de rectángulo, texto, imágenes,
transparencia ni recortes dentro de la celda.

## Cifras (23 de diciembre de 2026, LTO, máquina con carga 30 a 80)

Semillas 752963560 (`outg7`, 992 px) y 583182623 (`outg8`, 1008 px), contra la
respuesta de la arena:

| | dif | p99 | máx. | instr. | CPU | tiempo |
| --- | --- | --- | --- | --- | --- | --- |
| `outg7` p1 | 0,32 | 3 | 6 | 0,48 G | 0,04 s | 20 a 40 ms |
| `outg7` p2 | 0,22 | 2 | 9 | 3,24 G | 0,34 s | 64 a 100 ms |
| `outg8` p1 | 0,45 | 5 | 12 | 0,50 G | 0,04 s | 21 a 34 ms |
| `outg8` p2 | 0,25 | 3 | 12 | 3,65 G | 0,36 s | 64 a 90 ms |

Dos semillas más, generadas aparte: 98765 (992 px) da 0,46 / 0,34 (p99 3 y 4)
y 4242 (1008 px), 0,27 / 0,21 (p99 2 y 3).

La base daba error en las cuatro. **El objetivo de 60 ms en la página 2 no queda
demostrado**: con esta carga no baja de 64 ms. 100 vueltas de cada página y 1,
2, 3 y 10 hilos dan una sola huella.

El `babel` anterior (`outn5`, `outn6`, a 700, 992, 1000 y 1008 px) da los mismos
bytes con **entre un 1,5 y un 4 % más de instrucciones** que la base.

## Qué pesa

La página 2 gasta casi todo en integrar píxeles de borde de celdas grandes:
recortar polígonos contra los trapecios y sus hijos. Engrosar la cuadrícula de
64 a 16 partes bajó de 4,4 a 3,5 G.

## Límites

- 4096 bordes y 256 capas por celda; 2^14 trapecios por celda y 2^19 en el
  modelo; 2^24 operaciones de descomposición. Pasado un tope, camino general.
- Un píxel de una celda con figuras gasta hasta cuatro veces `PIXEL_WORK`.
  Con menos, figuras cruzadas y dos niveles de hijos daban p99 16 contra un
  modelo lento (`tests_shapes.rs`).
- Con dos niveles de hijos, ese modelo lento se aparta hasta 2,5 de media en
  celdas de 31 px (con solo cajas, 1,2): un hijo visto a medias pesa su media.
- Un mosaico reescalado por un XObject que no se vea desde sus `Do` usa la
  escala mínima de aplanado que le toque.

## Hostiles (992 px)

Treinta agujas cruzadas o cuarenta círculos por celda en 120 niveles no se
compilan y fallan en menos de 0,2 s, como en la base. Sin los topes, el primero
pasaba de 60 s y 1 GB. Tres círculos por celda, que la base rechaza, se dibujan
en 0,1 a 1 s.

## El camino general

Sigue dando error con un mosaico anidado hondo que `nest` rechace. Resolver ahí
con su color medio un nivel menor que el píxel pide calcular la media de una
celda cualquiera; no entra en este encargo.
