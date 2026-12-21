# Hilos 3b: una sola espera, calibrada al arrancar

Base: `feat/hilos-3` (9b5a244). Máquina: M5 (4+6 núcleos) con **carga de 10 a 48**
mientras se medía (otros agentes): los tiempos sueltos valen poco, los
instrucciones retiradas sí.

## Qué cambia

- `sys::threads` guarda un solo dato: lo que cuesta despertar un hilo
  (`wake_cost`), que fija `calibrate_wake` al arrancar y afinan los despertares
  reales (`learn_wake`, mediana de los cinco últimos). Antes de saberlo vale
  cero.
- `warm_up` calibra antes de crear el pool: duerme un hilo 2 ms, lo despierta 7
  veces con `threads::wait` (así `slow-wake` lo alarga igual) y toma la mediana.
  Tope: 60 ms, también si el hilo no vuelve.
- Presupuesto de giro (pool, `spin_wait` de la puerta y `Signal`): cero si
  despertar cuesta menos de 400 µs; si no, el doble del coste, con tope de
  20 ms. Con cero, `rouse` y `rouse_and_wait` no hacen nada.
- `Signal` vive en `src/handoff.rs` y usa ese dato. `diag` lleva
  `despertar_medido_us`.

## Lo medido

Coste calibrado sin retraso, 30 arranques de `guiones` (carga 13): mínimo 5 µs,
mediana 7 µs, máximo 201 µs. Con `slow-wake`: 2000 µs → 2510 µs y 5000 µs →
6260 µs (la espera con plazo del sistema suma de 0,5 a 1,3 ms).

¿Depende de cuánto lleva dormido el hilo? Aquí no: dormido 0,3 / 3 / 30 ms,
mediana de 9 despertares, carga 23: 3-4 / 3-5 / 6-8 µs. Dormirlo 2 ms basta.

Sin retraso, instrucciones retiradas (mínimo de 9-25 turnos alternos contra
`main`+109): entre −0,0 % y +0,4 % salvo `babel` p1 (+0,9 %, 4 M de instrucciones
en total) y `enigma` (−3,8 %). El mínimo, no la mediana: con carga 30 la misma
base va de 9,5 a 15 G en `enigma` por los giros del sistema.

Con retraso la mejora contra la base es clara (`abismo` 3 100 → 800-900 ms con
5 ms; `babel` p2 36 → 10-24 ms), pero **con carga ≥ 15 el detector de
expulsiones de 2a apaga el giro** y la mediana pasa de 1,15 veces (con carga
10 sí: `babel` p2 1,11, `oraculo` 1,06, `infinito` p982335 1,18). No lo he
tocado: con la máquina vacía no he podido comprobar el criterio.

## Tras la revisión

- Un pánico de un hilo de bandas con el cerrojo de su cola tomado abortaba el
  proceso (segundo pánico al limpiar, con el cerrojo envenenado): ahora
  `finish` va fuera del cerrojo y la limpieza acepta el cerrojo envenenado.
- El coste es la **mediana de los cinco últimos despertares**, no una media
  móvil: con la media, un solo despertar de 20 ms subía el coste de 7 µs a
  5 ms y encendía el giro durante los nueve siguientes.
- Una calibración que pasa de 20 ms no fija el coste (máquina sin núcleos
  libres, no despertar caro). Con un solo hilo no se calibra.
- `rouse_and_wait` no espera con más hilos libres que cupo de giro.
- `diag`: `despertar_medido_us` son dos números, el calibrado y el de ahora.
- Con el detector de expulsiones activo tampoco giran las esperas de las
  tuberías (`spin_budget` da cero).

Comprobado con carga de 15 a 50: 642 pruebas tres veces seguidas, los 15
dibujos idénticos con todos los hilos y con uno (semilla 186718383),
conformidad 33/33, estabilidad 26/26, fuzz 150/150, y 216 ejecuciones con 0, 2 y
5 ms de retraso (ocho sesiones, y el `abismo` de la semilla 836952754) sin
ningún cuelgue ni fallo.

## Con la máquina cargada

`abismo` de la semilla 836952754 (el que va por la tubería en flujo), mínimo y
mediana en turnos alternos contra `main`:

| retraso | `main` | rama | carga |
|---|---|---|---|
| 0 | 414 / 466 ms | 436 / 508 ms | 12-15 |
| 2 ms | 1586 ms (mediana) | 1205 ms | 44 |
| 5 ms | 3166 ms (mediana) | 878 ms | 20 |

Sin retraso la rama pierde del 5 al 9 % con la máquina cargada: los despertares
reales tardan entonces más de 400 µs, el coste aprendido sube (se ha visto de
7 a 1783 µs dentro de una misma tanda) y las esperas ceden el turno en vez de
dormir (48 000 cambios de contexto frente a 10 700). Con las mismas
instrucciones (30,42 G). Cortar el giro cuando ceder el turno tarda quita esa
pérdida, pero con carga quita también toda la ganancia con retraso (5 ms: 3882 →
3802 ms), así que no se ha dejado.

## Con la máquina casi vacía

Sin otros agentes compilando ni midiendo (quedaba un proceso ajeno en un
núcleo). Rama con `main` en `5120708` fusionado; mínimo / mediana en turnos
alternos.

Sin retraso, sesiones a 1000 px (14 turnos en `out836`, 10 en `out186`):

| sesión | `main` | rama |
|---|---|---|
| `abismo`, semilla anterior (en flujo) | 263 / 280 ms | 269 / 279 ms |
| `abismo`, semilla de la ronda (por regiones) | 635 / 689 ms | 657 / 739 ms |
| `gigapixel` | 1 121 / 1 812 ms | 1 266 / 1 841 ms |
| `malla` | 203 / 238 ms | 192 / 237 ms |
| `cebolla` | 141 / 157 ms | 130 / 154 ms |
| `ovillo` | 54 / 75 ms | 68 / 76 ms |
| `infinito` 999999 | 6,0 / 7,8 ms | 5,9 / 8,2 ms |
| `fractal` | 7,8 / 9,6 ms | 7,5 / 8,3 ms |

Interactividad, proceso a proceso alternado (15 rondas): scroll 2,22 / 2,61 →
2,27 / 2,58 ms; salto 2,58 / 3,08 → 2,59 / 2,84 ms; zoom 14,6 / 16,3 → 14,8 /
16,4 ms; gigante 382 / 417 → 386 / 474 ms.

Empate en todo salvo el `abismo` por regiones, que pierde en la mediana (+7 %
en la sesión, +14 % en el gigante) con el mismo mínimo: ese camino deja de
usarse en cuanto el abismo endurecido vuelve al flujo (Abismo 16).

Con retraso (`slow-wake`, 7 turnos; 5 en `gigapixel` y `malla`):

| sesión | retraso | `main` | rama |
|---|---|---|---|
| `abismo`, semilla anterior | 0 | 325 / 410 ms | 344 / 422 ms |
| | 2 ms | 1 274 / 1 287 ms | 424 / 450 ms |
| | 5 ms | 3 055 / 3 127 ms | 748 / 871 ms |
| `abismo`, semilla de la ronda | 0 | 604 / 663 ms | 515 / 619 ms |
| | 2 ms | 659 / 751 ms | 636 / 688 ms |
| | 5 ms | 1 123 / 1 194 ms | 1 062 / 1 137 ms |
| `gigapixel` | 0 | 964 / 1 091 ms | 995 / 1 071 ms |
| | 5 ms | 1 188 / 2 064 ms | 1 413 / 1 775 ms |
| `malla` | 0 | 177 / 192 ms | 179 / 185 ms |
| | 5 ms | 217 / 231 ms | 194 / 211 ms |

La pregunta que quedaba (si nuestros propios hilos bastan para encender el giro
sin carga ajena) sale que no: sin retraso la rama va como `main`.
