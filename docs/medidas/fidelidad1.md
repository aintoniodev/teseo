# Fidelidad 1: ovillo y guiones según `medir/referencia.py`

Rama `feat/fidelidad-1` (desde 4f816f5). Medido con la máquina cargada (carga 20 a 75), en turnos alternos con la base `teseo_m110`.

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
