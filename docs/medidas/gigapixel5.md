# Gigapíxel 5: la imagen con predictor PNG

Desde el 22-12-2026 la arena escribe el gigapixel con `/Predictor 15` y los cinco filtros desordenados. La imagen caía en la lectura entera y daba «imagen demasiado grande».

Ahora una imagen RGB de más de 256 MiB que solo lleva Flate, con o sin predictor, se descomprime al dibujar. El predictor se deshace por bloques de filas mientras se infla (`src/filters/predictor/parallel.rs`): desde la primera fila sin filtro o `Sub` de cada bloque no hay dependencia con el anterior.

Medido en un M5 con la máquina muy cargada (carga de 35 a 70): valen las instrucciones, no los tiempos.

| 992 px, con LTO | instrucciones | CPU de usuario | memoria |
|---|---|---|---|
| gigapixel sin predictor, base `ff2de87` | 124,7 G | 7,8–8,0 s | 205–221 MB |
| gigapixel sin predictor, esta rama | 124,5 G | 7,8–8,0 s | 220–222 MB |
| gigapixel con predictor, base | error | | |
| gigapixel con predictor, esta rama | 144,1 G | 11,0–11,3 s | 298–303 MB |

Sin cortes (solo `Paeth`, 20.000 px de lado, sin LTO): 1,79 s frente a 0,69 s del gemelo sin predictor, 264 MB. La cadena va en serie.

## Medido y no hecho

Banco suelto de Paeth, 0,53 GB de filas de 46.341 píxeles:

| variante | instrucciones | ciclos |
|---|---|---|
| escalar (la que queda) | 8,3 G | 3,1 G |
| escalar, dos filas entrelazadas | 8,2 G | 2,6 G |
| NEON, un píxel por paso | 4,9 G | 2,8 G |
| NEON, cuatro filas en un vector, cada una un píxel por detrás | 2,2 G | 1,1 G |

La última serviría para los ficheros sin cortes, que no se pueden repartir entre hilos. Pide `unsafe` en `src/sys.rs` y, con filtros mezclados como los de la arena, se estima que casi no ganaría (no medido).
