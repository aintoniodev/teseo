# Fidelidad 1: ovillo y guiones según `medir/referencia.py`

Rama `feat/fidelidad-1b` (segunda vuelta, sobre `main` en 5120708; antes `feat/fidelidad-1`, desde 4f816f5). Medido con la máquina cargada (carga 20 a 75), en turnos alternos con la base `teseo_m110`.

## Fidelidad (cumplida)

| Sesión  | dif base | dif rama | meta   |
|---------|----------|----------|--------|
| guiones | 1,1548   | 0,0000 (41 píxeles difieren en 1) | ≤ 0,02 |
| ovillo  | 3,7589   | 0,6351   | ≤ 0,65 |

`out836` da las mismas cifras (mismos PDF). Las otras 13 sesiones salen byte a byte iguales a la base, con un hilo y con todos; la salida de guiones y ovillo es idéntica con un hilo y con todos. Pruebas: 622 pasan. Eje: 33/33, 26/26, 150/150.

## Tiempo (no cumplido)

| Sesión  | Config. | base min / mediana | rama min / mediana | instrucciones base → rama |
|---------|---------|--------------------|--------------------|---------------------------|
| guiones | todos los hilos | 1,4 / 1,9 ms | 2,1 / 2,8 ms | 0,106 → 0,184 G |
| ovillo  | todos los hilos | 62,5 / 74,8 ms | 90,0 / 101,4 ms | 4,69 → 8,27 G |
| guiones | 1 hilo  | 3,6 / 7,3 ms | 9,8 / 11,9 ms | 0,105 → 0,183 G |
| ovillo  | 1 hilo  | 202 / 232 ms | 392 / 432 ms | 3,79 → 7,78 G |

Meta: guiones ≤ 1,2 ms de mediana y ovillo no peor que la base.

- **Ovillo:** celdas de un píxel (no dos) y reparto exacto entre las dos filas que cruza cada celda. Hay 183 M de pasos de celda en la página (333 mil agujas, unos 550 pasos cada una), el doble que con celdas de dos píxeles, y las rejillas por hilo pesan cuatro veces más (156 MB frente a 119 MB). Con celdas de dos píxeles y sin reparto de fila el dif sube a 0,71 (> 0,65).
- **Guiones:** el modelo por centro de píxel pinta tramos de un solo color entre cruces de borde (unos 380 por fila); cada cruce cuesta ~100 instrucciones.
- Camino siguiente (ovillo): depositar por tramos de fila con una segunda diferencia sobre la rejilla (un depósito por cruce de fila, no por celda) o rejillas `u16` con escala menor; en guiones, calcular los cruces de cada familia con la anchura constante de las franjas, sin divisiones.

## No comprobado

- Prueba de despertar lento (`--features slow-wake`, `TESEO_WAKE_DELAY_US` 5000 y 2000): no se ha medido; solo se comprobó que compila y pasa clippy con la característica.
- Mediciones de 30 turnos para sesiones de menos de 10 ms (se hicieron 9 a 20) y `esperas`/`despertar_us` de `diag`.
- `rank/testigos.py` sobre babel, gigapixel y abismo: no hay renders de esas sesiones en el conjunto medido (las sesiones no se tocaron: salen byte a byte iguales a la base).
- `rank/duro.py` con piezas debajo y encima: guiones ya dibuja sin error (2,7 ms → 737 ms), pero el cociente (270×; ovillo 134×) y «fuera de las piezas dif 0» dependen de Capas 1.

## Segunda vuelta (rama `feat/fidelidad-1b`)

Con `ovillo.rs` borrado (una sola implementación, `density.rs`), el trazo con tono solo con periodo ≤ 1/16 px (B) y el muestreo por centro solo con guiones en cada franja (C), medido sobre `main` en 5120708 con `teseo_m111`. Tests: 628 pasan; fmt y clippy (también con `slow-wake`) limpios; ejes: estabilidad 26/26 y fuzz 150/150; `cycles_and_depth_limits` pasa.

### A. Comprobación por muestreo de las agujas

Estadístico (`density/check.rs`): 32 filas y 32 columnas de muestra a intervalos regulares (separación de 31 px en una página de 1000), 8 puntos por píxel; la unión exacta de las agujas que cruzan cada línea se compara por tramos de 512 px con el modelo, con `ln((área exacta + 0,05) / (área del modelo + 0,05))`, área `−ln(1 − cobertura)`. Se descarta si el mayor |logaritmo| de un tramo pasa de 0,34 o la media con signo pasa de 0,23. Todo en enteros y uniones de bits: no depende de los hilos.

| Caso | máx. tramo | media | quién lo decide |
|---|---|---|---|
| ovillo de la arena (`out186` = `out836`, misma geometría) | 0,213 | 0,103 | pasa |
| bola de agujas al azar (6000 / 12 000) | 0,149 / 0,075 | 0,013 / 0,013 | pasa |
| bola + peine de 100×100 px | 0,342 | 0,058 | en el umbral (daño visual < 1 %) |
| bola + peine de 200×200 px | 0,551 | 0,117 | se descarta (2,6× el ovillo) |
| bola + peine de 300×300 px | 1,132 | 0,221 | se descarta |
| abanico de 5000 | 0,547 | 0,485 | se descarta (la media, 2,1×) |
| peine, copias, peines cruzados, tira, abanico de 2000, rayos gordos | — | — | los descartan las condiciones previas (dirección, tamaño, base) antes de llegar aquí |

**Margen: no se llega a 3× a cada lado.** El ovillo de la arena no es una bola al azar (su discrepancia con lo exacto es 0,21 frente a 0,015 de una bola al azar), y el contraejemplo más difícil (bola + peine de 200×200) está a 2,6× de él. El umbral queda en la media geométrica: 1,6× por debajo del contraejemplo y 1,6× por encima del ovillo. Con tramos de 64 a 256 px y 8 líneas el margen era 1,5×; con 512 px y 32 líneas es el mejor que se ha medido.

Coste: 40 M de instrucciones de 9 400 M (0,4 %; con 8 líneas era igual de pequeño), por debajo del 5 %. Cabría más muestreo, pero no mejora el margen: el límite es el propio ovillo.

**Límite conocido:** una estructura ordenada de menos de 31 px de lado puede caber entre dos líneas de muestra; y una que ocupe menos de una quinta parte de la página de lado se diluye en el tramo de 512 px y queda por debajo del umbral (un peine de 100×100 px da 0,34). En la prueba el peine de 200×200 px ya se descarta.

### B y C

Pruebas: `many_visible_dashes_are_unsupported_not_a_tone` (5 millones de guiones visibles: error), `fine_period_decides_by_period_in_every_band` (periodo de 1/32 px, mismo tono en todas las bandas), `dash_tone_counts_overlapping_caps_once` (los tres extremos con huecos más cortos que el ancho, contra una cuadratura bruta; 0,31 con extremos cuadrados) y `a_continuous_line_among_dashed_ones_is_not_sampled_by_its_center` (C, contra el modo exacto).

### Fidelidad y resto

`fid.sh`: guiones 0,0000, ovillo 0,6351 (por la ruta rápida, ~90 ms) en `out186` y en `out836`. Las otras 13 sesiones salen byte a byte iguales a `m111_186` con todos los hilos y con uno (`review.sh`). No se ha vuelto a medir byte a byte guiones y ovillo entre 1 hilo y todos con `cmp` aparte; el diseño es de sumas en enteros.

### D. Velocidad: no cumplida

Medido en turnos alternos con `teseo_m111` (`review.sh`, carga 16 a 37): guiones 2,0 → 2,6 ms (mínimo), 2,2 → 2,9 (mediana), 0,106 → 0,184 G; ovillo 59,2 → 94,6 ms, 70,1 → 99,4 (mediana), 4,69 → 8,97 G, 118 → 159 MB. Metas: guiones ≤ 1,9 ms y ≤ 0,11 G; ovillo ≤ 75 ms y ≤ 5 G: no se llega.

- **Ovillo:** el bucle de celdas (`Line::run`) son unas 44 instrucciones por celda (perfil con `sample`: 80 % del tiempo en ese bucle) y hay 183 M de celdas, el doble que con celdas de dos píxeles. Probado y descartado: reparto sin ramas entre las dos filas (más lento: 10,3 G) y reparto triangular entre filas (no más rápido y el dif sube a 0,744). La ruta que queda es la segunda diferencia por tramos de fila; ojo, con pendiente media 0,44 un cruce de fila cada 2–3 celdas deja tramos cortos y la división por cruce se come la ganancia, así que haría falta calcular el cruce de forma incremental, y las celdas con escala fraccionaria exigirían `u64` o más precisión.
- **Guiones:** `fill` de tres bytes en tramos cortos llama a `memset_pattern16` (30 % de las muestras del perfil); una escritura a mano de los tramos cortos solo bajó de 0,188 a 0,183 G, no se dejó. Las instrucciones por turno de la sesión incluyen la espera activa de los hilos.
