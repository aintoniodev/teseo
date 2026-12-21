# Pool 1: ¿el reparto depende de que los hilos despierten a tiempo?

Resultado: **no se reproduce**; no se cambia el código. Máquina: M5 (4+6 núcleos),
`uptime` entre 7 y 29 de carga durante las pruebas. Mínimo de 3-5 repeticiones;
«núcleos» = (user+sys)/real. Binarios: `teseo_m98` (base) y `kret-pdf-engine`.
Competencia: N procesos `perl -e 'while(1){}'` lanzados y parados por PID.

## Con y sin competencia (página 1, mínimo)

| PDF | carga | teseo página (s) | núcleos | kret página (s) | núcleos |
|---|---|---|---|---|---|
| abismo | 0 | 0,283 | 6,3 | 0,486 | 2,0 |
| abismo | 10 | 0,469 | 4,9 | 0,915 | 1,7 |
| abismo | 20 | 0,612 | 3,5 | 1,365 | 1,1 |
| abismo | 40 | 1,139 | 2,0 | 2,582 | 0,6 |
| gigapixel | 0 | 1,039 | 8,1 | 2,036 | 6,8 |
| gigapixel | 10 | 1,968 | 4,6 | 4,249 | 3,9 |
| malla | 0 | 0,173 | 6,9 | 0,221 | 6,9 |
| malla | 10 | 0,200 | 6,2 | 0,386 | 4,4 |
| malla | 20 | 0,185 | 6,0 | 0,480 | 3,9 |
| malla | 40 | 0,387 | 3,4 | 0,667 | 2,5 |

Instrucciones retiradas constantes (abismo 30,4 G, malla 13,1 G, gigapixel 121 G)
con cualquier carga: el trabajo es el mismo.

## Despertares lentos simulados

Retraso artificial (solo en una prueba, retirado después) de `POOL_DELAY_US` antes
de que cada hilo del pool empiece su tarea, sin competencia:

| retraso | abismo (s / núcleos) | malla | gigapixel |
|---|---|---|---|
| 0 | 0,282 / 6,3 | 0,185 / 6,2 | 0,957 / 8,0 |
| 1 ms | 0,248 / 6,9 | 0,151 / 7,3 | 0,958 / 8,5 |
| 5 ms | 0,247 / 7,0 | 0,165 / 6,4 | 1,186 / 7,4 |
| 20 ms | 0,310 / 6,1 | 0,262 / 4,6 | 1,381 / 6,5 |

Incluso con 20 ms de despertar tardío el reparto aguanta: las tareas del pool
son largas y los trozos finos, así que quien llega tarde aún encuentra trabajo.

## Qué queda sin explicar

En los datos de la arena (`resultados.jsonl`, 2026-12-20T21:46) hasta `fractal`
tuvo real 0,397 s con CPU 0,057 s (0,14 núcleos) para una página casi vacía, y
`abismo` real 3,355 s frente a 2,593 s de CPU. Eso es espera ajena al pool:
arranque con la máquina saturada o lectura en frío del PDF (abismo 128 MB,
gigapixel 2,6 GB, mapeados con mmap). Una copia de abismo escrita con
`F_NOCACHE` no dio lecturas lentas aquí (0,289 s), y `purge` exige sudo, así que
la lectura en frío no se pudo comprobar. Con competencia de hasta 40 procesos,
Teseo sigue por delante de kret-pdf-engine en las mismas condiciones.

## Qué haría después
Repetir en la M1 Pro con `purge` entre medidas para separar disco en frío de
reparto, y registrar `real`, `cpu` y fallos de página por fase.
