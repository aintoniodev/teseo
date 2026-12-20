# `babel`, novena vuelta: el zoom × 10^20 (página 2)

**La meta no se alcanza.** Objetivos: ≤ 3 ms y ≤ 1,0 ms (10× sobre BoquitaPDF 1.6.0, 10,0 ms). Mínimo de `pagina` de esta rama: **8,3 a 9,5 ms** con la máquina cargada (carga media de 8 a 35).

## Cifras (20 de diciembre de 2026, lado 1000 px)

- **`pagina` alterno, 14 turnos por lado** (carga 7,3 antes y después): main 11,3 ms, rama 9,5 ms (mínimos). En `review.sh` (12 turnos, carga 22 a 38): 10,8 → 9,2 ms. El tiempo de pared es ruidoso; la señal fiable son las instrucciones.
- **Instrucciones retiradas** (`/usr/bin/time -l`): 0,869 G → 0,629 G (−28 %). Página 1 de `babel`: 0,087 → 0,088 G. `guiones`, `fractal` e `infinito`: iguales.
- **Fases de `nest_bench`, página 2** (mínimos):

| Fase | main, todos | rama, todos | main, 1 hilo | rama, 1 hilo |
| --- | --- | --- | --- | --- |
| montar | 0,52 ms | 0,53 ms | 0,65 ms | 0,67 ms |
| reconocer | 0,36 ms | 0,36 ms | 0,36 ms | 0,37 ms |
| dibujar | 6,38 ms | 5,0 ms | 39,4 ms | 30,7 ms |
| total | 7,35 ms | 6,0 ms | 40,5 ms | 32,0 ms |

- **Exactitud** (`sesgo`, lado 1000, 64×4): error propio rms 0,802 (main 0,748), sesgo global −0,021 (main −0,021), |dif| media 1,139, p99 9. Igual con 1 hilo y con todos, y con las dos semillas (`out/`, `out836/`). Contra main el render de la página 2 difiere: media 0,027, rms 0,295, p99 1, máx 18.

## Qué se hizo (todo en `src/render/fast/nest/`)

1. `block.rs`: el dibujo de cada baldosa pasa a bloques jerárquicos (solo en bloques de ≥ 2^17 píxeles; la página 1 sigue por el bucle plano). Un bloque dentro de una sola casilla maciza se rellena de golpe; si cabe en una tabla de fase se recorre con la tabla; si no, se parte en 4 hasta 4×4. Los píxeles de hoja que caen enteros en una casilla maciza, vacía o hija con tabla se resuelven sin la cadena.
2. `green.rs`: `edge_with_tables`. En un píxel de borde que cruza casillas, las piezas hijas casi llenas o casi vacías (fracción ≤ 0,1 o ≥ 0,9) usan el valor de la tabla de fase del píxel entero por la fracción; las demás siguen exactas. Con umbral 0,2 el rms de `sesgo` llegó a 0,92 (demasiado cerca de 1,0), así que se queda en 0,1.

## Dónde se va el tiempo

Un hilo, ~31 ms: integración exacta (píxeles de borde con fracción media y relleno de las tablas) ≈ 37 %; `pixel_at` y hojas ≈ 25 %; `tunnel_step`/`tile_region`/`uniform_slot` ≈ 10 %; relleno macizo ≈ 5 %; consulta de tablas ≈ 4 %. Con todos los hilos: `montar` + `reconocer` ≈ 0,9 ms (fuera de `nest`) y las tablas de fase (4 formas de 48×48, ~1,1 ms de pared) se construyen **antes** de dibujar, sin solaparse. Aun con dibujo gratis, 1,0 ms exigiría vaciar también `montar` y `reconocer`.

## Qué haría después

- Solapar el relleno de las tablas con los bloques macizos (hoy van en serie, ~1 ms).
- Abaratar las piezas exactas de fracción media (~110 mil píxeles a ~250 ns): tablas de borde por orientación del corte en vez de integrar.
- Bajar `montar` y `reconocer` (≈ 0,9 ms, fuera de este encargo).
- Probado y descartado: `PHASE_N` 32 o 24 (poco ahorro, más error); bloque mínimo 2 o 1 (más instrucciones); desplazar hacia dentro el borde aproximado (rms 3,08); umbral 0,25 a 0,35 (0,558 a 0,523 G, pero rms de render 0,65 a 0,9).
