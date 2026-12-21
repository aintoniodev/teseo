# Despertar 1: por qué la arena midió `abismo` nueve veces más lento que aquí

Resultado: **se reproduce con un retraso de 2 a 5 ms en cada despertar de hilo**.
Este cambio no arregla nada todavía: añade el diagnóstico por paso y la forma de
reproducirlo. Base: `main` 5c33a95. Máquina: M5 (4+6 núcleos), carga 4-8.

## Lo que midió la arena

M1 Pro, 20 de diciembre, commit 6773e16. «Núcleos» es CPU entre tiempo real del
proceso.

| Sesión | Arena: página | Arena: núcleos | Aquí: página | Aquí: núcleos |
|---|---|---|---|---|
| `abismo` | 3 338 ms | 0,77 | 246 ms | 6,7 |
| `gigapixel` | 4 416 ms | 2,36 | 1 030 ms | 7,6 |
| `malla` | 455 ms | 3,18 | 157 ms | 6,8 |
| `cebolla` | 214 ms | 4,73 | 98 ms | 6,6 |
| `ovillo` | 81 ms | 3,93 | 45 ms | 4,7 |
| `oraculo` | 11,1 ms | 2,35 | 3,6 ms | 3,3 |

La CPU gastada allí es la de aquí por 1,3-1,5, como en los demás lectores: el
trabajo es el mismo y lo que sobra es espera.

## Lo que se probó antes y no lo explica

- Competencia de otros procesos y un retraso solo en los hilos del pool
  (`pool1.md`): `abismo` y `gigapixel` no usan el pool, así que esa prueba no
  tocaba sus tuberías.
- Archivo fuera de la caché del sistema: aquí leer en frío `gigapixel` (2,66 GB)
  cuesta 0,07 s más y `abismo` nada.
- Dos hilos del pool con prioridad de fondo: sin efecto (en el M5 comparten
  frecuencia con los demás núcleos de eficiencia).

## La reproducción

Con la feature `slow-wake`, cada hilo que despierta de una espera sigue dormido
`TESEO_WAKE_DELAY_US` microsegundos más, con el cerrojo suelto. Mínimo de 2-3
tomas:

| Sesión | 0 | 500 µs | 2 ms | 5 ms | 20 ms |
|---|---|---|---|---|---|
| `abismo` | 302 ms, 6,2 núcleos | 412 ms | 1 279 ms, 1,2 | **3 107 ms, 0,5** | 12 396 ms |
| `gigapixel` | 1 094 ms, 7,6 | 1 100 ms | 5 170 ms, 1,6 | **4 311 ms, 2,1** | 2 533 ms |
| `malla` | 158 ms, 7,1 | 167 ms | 259 ms, 4,5 | 211 ms, 5,2 | 312 ms |
| `cebolla` | 105 ms, 7,2 | 107 ms | 118 ms | **161 ms, 4,8** | 503 ms |
| `ovillo` | 52 ms, 4,3 | 64 ms | 60 ms | **75 ms, 3,2** | 212 ms |
| `oraculo` | 3,8 ms | 4,2 ms | 8,1 ms | 15,2 ms | 28,6 ms |
| `infinito` p1 | 5,3 ms | 8,5 ms | 13,9 ms | 23,6 ms | |
| `firmamento` | 38 ms | 38 ms | 43 ms | 43 ms | 84 ms |
| `enigma` | 272 ms | 305 ms | 273 ms | 274 ms | 315 ms |

Con 5 ms salen el tiempo y los núcleos que publicó la arena en `abismo`
(3 338 ms y 0,77), `gigapixel` (4 416 ms y 2,36), `cebolla` (4,73 núcleos) y
`ovillo` (3,93). Las sesiones que casi no duermen (`firmamento`, `enigma`) casi
no cambian, igual que allí.

## Por qué pesa tanto

El campo `diag` de cada paso cuenta las esperas. Por página, sin retraso:

| Sesión | Esperas | Tiempo dormido, sumado entre hilos |
|---|---|---|
| `abismo` | 8 200-8 600 | 1,4-1,9 s |
| `gigapixel` | 5 500 | 1,7 s |
| `malla` | 2 500 | 0,3 s |
| `cebolla` | 1 100 | 0,18 s |
| `ovillo` | 400-1 400 | 0,22 s |

Las tuberías de `abismo` y `gigapixel` pasan el trabajo de una etapa a otra
miles de veces por página, y en cada paso alguien duerme. Además crean sus
hilos dentro de la página, fuera del pool. En el pool, cada región despierta a
sus hilos: aquí tardan de 13 a 100 µs (a veces 600) y con eso `oraculo` ya pasa
de 3,5 a 8,7 ms en alguna toma.

No se sabe por qué en aquella máquina despertar cuesta milisegundos. Los
lectores cuyos hilos giran en vez de dormir no lo notan.

## Qué hay ahora

- `diag` en las líneas `abrir` y `pagina`: CPU, fallos de página, lecturas de
  disco, cambios de contexto, hilos, regiones y tareas del pool, lo que tarda
  una tarea en arrancar (`despertar_us`, media y máximo), esperas y tiempo
  dormido. La arena guarda esas líneas tal cual: la próxima medición dirá
  cuánto tarda allí un despertar.
- `despertar_medido_us` en `diag` (Hilos 3b), dos números: lo que costó
  despertar un hilo dormido al calibrar al arrancar (`warm_up`, 60 ms como
  mucho, mediana de 7 despertares tras dormir 2 ms) y lo que cuesta al acabar
  la página (mediana de los cinco últimos despertares reales). Es el único
  dato del que dependen el pool y las esperas de las tuberías: por debajo del
  umbral no se gira nada; por encima, el doble del coste, con tope de 20 ms.
  Si la arena mide aquí milisegundos, la hipótesis del retraso de despertar es
  cierta; si el primero es pequeño y el segundo no, despertar solo es caro
  tras dormir mucho.
- `slow-wake`: `cargo build --release --features slow-wake` y
  `TESEO_WAKE_DELAY_US=5000`. Sin la feature no hay código de retraso.
- Al abrir se pide al sistema que lea el archivo por adelantado
  (`F_RDADVISE`): con el archivo en caché cuesta 13 ms en 2,66 GB y 0,2 ms en
  128 MB; en frío lee en tramos grandes. No cuenta como memoria del proceso.

## Qué haría después

1. Pool: que los hilos giren unos milisegundos antes de dormir, para que la
   primera región de una página no espere a nadie.
2. Tuberías: hilos del pool en vez de hilos nuevos, y márgenes en las colas
   para que la etapa que manda nunca se quede sin trabajo aunque otra tarde
   5 ms en despertar.
3. Aceptación: con `TESEO_WAKE_DELAY_US=5000`, ninguna sesión por encima de
   1,25 veces su tiempo sin retraso.
