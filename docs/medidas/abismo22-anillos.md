# Abismo 22: los anillos girados

Con la rejilla girada, 2,48 M de los 2,48 M de anillos de `outg7` a 992 px son
trazos finísimos (ancho de centésimas de subcelda, lado de medio a un píxel):
unos 10 M de segmentos. Cada anillo calculaba la matriz a subpíxeles y dos
`hypot`; cada lado, otro `hypot`, el recorte a la banda y una comprobación de
banda por subcelda. Cada cuadrilátero era un contorno de 68 puntos (1 KB).

## Qué cambia

- Lo que comparten los anillos de una rejilla se calcula una vez (`Rings`).
- Un anillo que cae entero en la banda, con dos subceldas de margen, recorre
  sus lados sin recortarlos ni comprobar cada subcelda.
- El largo de cada lado es `sqrt`, no `hypot`: recortado a la banda no desborda.
- Los cuadriláteros son cuatro puntos.

El orden de las sumas en el lote es el de antes: mismo dibujo.

## Cifras (`main` 8bd014f7 frente a la rama, LTO, 992 px)

| | Instrucciones, 1 hilo | Instrucciones, 10 hilos | CPU, 10 hilos |
|---|---|---|---|
| `outg7` (girado) | 33,91 → 31,60 G | 37,28 → 34,91 G | 2,89 → 2,63 s |
| `outg8` (girado) | 33,89 → 31,89 G | 37,19 → 34,93 G | 2,88 → 2,67 s |
| `outn5` (recto) | 29,41 → 29,37 G | 32,33 → 32,31 G | 2,34 → 2,38 s |

CPU de una sola medida con la máquina muy cargada: orientativa.

## Comprobado

- Mismos bytes que `main` en el abismo de `outg7`, `outg8`, `outn5` y `outn6`
  a 700, 992, 1000 y 1008 px con 1, 2, 3 y 10 hilos (64 de 64).
- 100 vueltas de `outg7` con una sola huella, la de `main`.
- `--features slow-wake` con 0, 2000 y 5000 µs: mismos bytes (binario sin LTO,
  sin comparar tiempos).

## Lo que queda

El girado gasta todavía 2,2 G más que el recto (31,60 frente a 29,37). No se ha
vuelto a separar por pintado con LTO. Siguiente paso: hacerlo, y en los anillos
mirar el recorrido de `walk` (cuatro divisiones por lado y una marca de píxel
por subcelda). `flush_batch` pesa parecido en girado y recto.

No se probó NEON ni reutilizar aristas entre anillos: cambian de posición y el
orden de las sumas tiene que seguir siendo el mismo.
