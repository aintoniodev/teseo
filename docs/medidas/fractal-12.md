# `fractal` e `infinito` p1 por debajo de 2 ms: medidas y por qué no llegan

Sin cambios en `src/`: solo se añade `examples/fractal12_bench.rs` (abre el documento una vez y da mínimo y mediana por fase). Base: `main` 6773e16. La máquina estaba cargada (load 5 a 14): los tiempos son mínimos y los recuentos de instrucciones (`/usr/bin/time -l`, 1 hilo) sirven de contraste.

## Fases (mínimos, ms, 1000 px)

| fase | fractal todos | fractal 1 hilo | infinito p1 todos | infinito p1 1 hilo |
|---|---:|---:|---:|---:|
| escena | 0,77 | 0,78 | 1,77 (en frío; 0,50 con el documento ya abierto) | 1,64 |
| reconocer | 0,62 | 0,63 | 0,82 | 0,76 |
| hoja (nodo base) | 0,66 | 1,92 | 0,58 | 2,35 |
| niveles | 0,8 | 2,6 | 0,28 | 0,66 |
| página (dibujo) | 2,8 | 17,9 | 1,4–1,7 | 7,7 |

- Coste fijo (escena + reconocer, en serie): 1,4 ms en el fractal y 2,6 ms en infinito en frío.
- Con 1 hilo la página es el 70 % del fractal (18 de 27 ms). Con todos los hilos escala 6×, no 10×: el límite es cálculo, no memoria. Con 1 hilo, `SUPERSAMPLE` 1,5 no cambia la página (18,5 ms): no es la caché.
- Fractal: la plantilla tiene 5 colocaciones y 10 niveles. La página compone 5 grupos (≈1,2 M fusiones) y cada uno 5 colocaciones de la textura de 501² (≈1,6 M remuestreos con fusión).

## Dónde se van las instrucciones (fractal, 1 hilo, 480 M por repetición)

Quitando una pieza cada vez:

| pieza | instrucciones | 
|---|---:|
| todos los `fetch` + fusiones de `compose_texture` | 336 M (≈175 por colocación) |
| la fusión de los grupos en la página (solo `over_moments`) | 35 M |
| fusión `over_moments` en colocaciones (cuerpo de modos) | 53 M; con todo Multiply solo baja 5 % |
| `mask_row` (máscara radial del grupo Difference) | 32 M |
| resto (abrir, escena, reconocer, hoja, RGB) | 171 M |

El cuerpo de las fusiones no manda; manda el número de colocaciones (≈2,8 M) por unos 130 instrucciones cada una.

## Lo probado y descartado

| idea | resultado |
|---|---|
| página a media resolución (aproximado desde la salida actual) | media 2,31 (límite 2,1): no cabe |
| submuestreo adaptativo 2×2 con interpolación | a media 1,93 solo ahorra el 37 % de los píxeles; no compensa |
| `SUPERSAMPLE` 1,5 | fractal 1000: 1,76/7; infinito p1: 1,93/17; no acelera la página |
| nivel superior como textura (sin fusionar) a 2×, 1,25× y 1× | −0 %, −10 % y −17 % de instrucciones; error del fractal 1000: 1,66, 1,73 y 1,80 (límite 2,1) y de infinito p1: 2,22 (límite 2,64) |
| `grid` mínimo 1 en el nodo base | sin efecto medible |

Referencia actual (`main`, mismas bases): fractal 1000 1,63/6; fractal 250 1,46/5; infinito p1 1,36/13; p982335 1,57/14; p999999 1,08/11.

## Cuánto falta y qué haría

Quietos, `fractal` 5,1 ms (meta 3 y 1,85) e `infinito` p1 4,6 ms (meta 2,5 y 1,26). No he conseguido ninguna mejora verificable sin gastar fidelidad a cambio de un 10 % o menos.

Lo que sí daría el factor que falta:
1. Componer la página con NEON de 4 en 4 píxeles (estructura de arrays, no un texel de 8 `f32` por píxel): ataca los ≈130 instrucciones por colocación, que es lo único que pesa. Es una reescritura de `Pass::compose` y de `over_moments`.
2. En infinito, la escena en frío (1,8 ms frente a 0,5 con el documento abierto) y el reconocimiento (0,8 ms) en serie pesan más que el dibujo: precalentar o solapar con el nivel base.
3. Con el nivel superior a 1,25× y `SUPERSAMPLE` 1,5 en infinito (que sobra margen) se ganaría ≈15 %.
