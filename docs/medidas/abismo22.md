# Abismo 22: el hilo más cargado del abismo girado

Encargo: la página 1 del abismo girado (`outg7`, 992 px) en 300 ms. **No está
demostrado que se llegue.** Máquina de desarrollo (M5, 10 núcleos) con carga de
30 a 65 todo el tiempo.

## Dónde se iba

CPU de cada hilo (no depende tanto de la carga como la pared), binario sin LTO,
`outg7`, máximo entre los hilos de cada oficio, 5 rondas alternas:

| Oficio | Base: 4 bandas, 4 intérpretes | 8 bandas, 6 intérpretes, con las cajas fuera de la entrega |
|---|---|---|
| Bandas | 338 a 362 ms | 176 a 182 ms |
| Entrega (en serie) | 249 a 257 ms | 176 a 185 ms |
| Intérpretes | unos 200 ms | 153 a 163 ms |

Con cuatro hilos de bandas, cada uno solo ya gastaba más de 300 ms: cada hilo
tiene sus bandas fijas. En la entrega, lo más caro de preparar un bloque era la
caja de cada serie de glifos, que no depende de que el bloque se acepte.

Muestras con un hilo (`sample`, `outg7`): interpretar 38 %, dibujar 27 %,
inflar 11 %, preparar 9 %, el final por el camino general 5 %.

## Qué cambia

- Las cajas de las series se miden en el hilo que interpreta cada bloque.
- Bandas: `hilos - 2`. Intérpretes: tres cuartos de eso. Antes, la mitad cada
  uno.

## Comprobado

- Mismos bytes que la base en `outn5`, `outn6`, `outg7` y `outg8` a 700, 992,
  1000 y 1008 px con 1, 2, 3 y 10 hilos (64 de 64), y `bytes4.py` en `outg7`
  (52 de 52).
- 100 vueltas de `outg7` a 992: una sola huella.
- Coste con LTO (`outg7` / `outn5`): instrucciones de 37,59 / 32,92 G a
  38,44 / 33,20 G (+2 % / +1 %); memoria máxima de 150 / 163 MB a 170 / 174 MB.

## Despertar lento, como en Abismo 20

LTO y `slow-wake` en los dos, 9 turnos alternos, `abismo:1` a 1000 px, mediana
en ms (mínimo entre paréntesis). Carga de 37 a 46.

| Corpus | Retraso | Base | Nuevo |
|---|---|---|---|
| `outn5` | 0 µs | 1451 (865) | 1277 (730) |
| `outn5` | 300 µs | 1761 (1416) | 1600 (1042) |
| `outn5` | 2000 µs | 1601 (1266) | 1528 (1130) |
| `outn6` | 0 µs | 1054 (844) | 888 (753) |
| `outn6` | 300 µs | 1528 (1055) | 1326 (1162) |
| `outn6` | 2000 µs | 1563 (1307) | 1506 (1224) |
| `outg7` | 0 µs | 1467 (1032) | 1081 (922) |
| `outg7` | 300 µs | 1621 (1184) | 1421 (997) |
| `outg7` | 2000 µs | 2324 (1659) | 1890 (1532) |

La mediana mejora en las nueve (de 4 a 26 %). Las esperas suben de un 15 a un
65 %.

## Límites

- Con carga, un proceso con más hilos se lleva más procesador: la pared de la
  tabla favorece al reparto nuevo. Falta repetirla con la máquina en reposo. La
  CPU por hilo sí es comparable.
- La cifra de la arena es de un M1 Pro y no se ha medido.

## Lo que queda

1. La entrega sigue siendo serie (unos 180 ms de CPU): planear los trazos
   (`prepare_stroke_any`), absorber el trazado abierto enorme y repartir.
2. Dibujar e interpretar suman unos 2 s de CPU: hay que gastar menos.
3. Bandas que cualquier hilo pueda tomar, en vez de fijas.
