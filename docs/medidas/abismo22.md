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

## Segunda parte: preparar fuera de la entrega

La entrega gastaba, en CPU de hilo (binario sin LTO, `outg7`, 3 vueltas):

| Parte | Antes | Después |
|---|---|---|
| Total del hilo | 166 a 180 ms | 86 a 96 ms |
| Preparar (de ello repartir, unos 25) | 91 a 94 | 6 a 8 |
| Absorber el trazado abierto | 30 a 32 | 32 a 35 |
| Mandar a las colas | 10 a 16 | 14 a 16 |
| Casar el estado y aceptar | 5 a 6 | 6 a 7 |

De preparar, solo dependen de los bloques anteriores los trazos (su estilo
puede ser heredado) y la operación que continúa el trazado abierto. El resto lo
mide el intérprete (`render/fast/stream/measure.rs`) y la entrega inserta esas
operaciones en el reparto por bandas. Sustituye a las cajas de series de la
primera parte.

**El hilo más cargado casi no baja.** Ahora son las bandas, 180 a 187 ms (antes
178 a 194). Los intérpretes suben de 149-168 a 170-171. Las ocho bandas están
equilibradas (la mayor, un 3 % sobre la media), así que no se han hecho bandas
sin dueño fijo.

Comprobado sobre `34dffa2a`: 753 pruebas de `render::fast`, `content` y `flate`;
clippy `--all-targets`; 64 de 64 y 100 de 100 (`bytes4.py`, `outg7` y `outg8`)
con los mismos bytes; 100 vueltas con una huella. Con LTO, instrucciones de
37,41 / 32,33 G a 37,30 / 32,52 G (`outg7` / `outn5`) y memoria máxima de
193 / 194 a 201 / 208 MB.

**La pared no mejora con carga.** `wakecmp.py` contra `8209f9d3`, carga 39 a 65:
en 9 combinaciones de semilla y retraso (0, 300 y 2000 µs, 9 turnos) la mediana
va de -7 a +13 %. Repetidos los casos sin retraso con 15 turnos, en los dos
órdenes, la mediana de la rama sale igual o peor (0 a +14 %) y el mínimo no se
decide. Falta medirlo con la máquina en reposo.

Lo siguiente en la entrega es absorber el trazado abierto (unos 33 ms) y mandar
(15 ms). Para bajar el hilo más cargado hay que gastar menos al dibujar o
repartir las bandas entre más hilos.

## Tope del reparto medido al interpretar

`0 0 999 999 re f` repetido da unas 30 000 operaciones por bloque que tocan
todas las bandas, y hasta 8 bloques adelantados guardaban a la vez su reparto.
Ahora un bloque con más de 2²¹ entradas lo prepara la entrega, como antes: los
ocho suman 64 MiB como mucho. El abismo a 4000 px llega a 8 753 (`outg7`) y
8 465 (`outg8`).

Memoria con 240 000 tiras de alto completo (binarios sin LTO), contra `main`
(`215b01ee`):

| Alto | `main` | Rama |
|---|---|---|
| 1000 px (entra en el tope) | 217 MB | 260 MB |
| 4000 px (lo pasa) | 1 335 MB | 1 336 MB |
| 16 000 px (lo pasa), huella a los 100 s | 11,5 y 14,0 GB | 10,8 y 11,2 GB |

A 16 000 px no acaba en 500 s en ninguna, así que la cifra no es el máximo de
la página. La huella la ponen los búferes de subpíxeles, que ya están en `main`.
