# Abismo 17: la pared del abismo no baja moviendo colas

Encargo: llevar el abismo (página 1 a 1000 px) de 0,27-0,40 s a 0,2 s.
**No se ha conseguido y el código queda como en `main` (`40eed53`).** Todo se
midió con la máquina muy cargada (carga de 15 a 65): la pared de aquí no vale
como cifra absoluta.

## Camino crítico

Instrumento de usar y tirar (commits `4c9ce39` a `5c2bcfe`, característica
`trace`), `stream_bench`, 9 repeticiones, 10 hilos, sobre `439cf35`.

Coste de cada etapa, tomando para cada bloque su mínimo entre repeticiones
(así pesa menos la carga):

| Etapa | CPU | Hilos | Por hilo |
|---|---|---|---|
| Inflar (decodificar y resolver) | unos 460 ms | 3 | 150 ms |
| Interpretar | unos 465 ms | 4 y el productor | menos de 120 ms |
| Dibujar | unos 300 ms | 4 de bandas | 60 a 105 ms |
| Preparar | 60 ms | el que entrega, en serie | 60 ms |

Ninguna etapa llega sola a 0,2 s. La tabla por hilo de la repetición más
rápida (pared de 663 ms por la carga; `preparar` y los envíos van dentro de
`entregar`):

| Hilo | Ocupado (ms) | Esperando (ms), y a quién |
|---|---|---|
| Entrega (1) | preparar 161, resto de entregar unos 50 | resultados del intérprete 136; hueco en las bandas 281 |
| Productor (1) | trocear y enviar; 84 interpretando | inflado 223; hueco en la cola de bloques, dentro de enviar (401) |
| Intérpretes (4) | 155 a 181 cada uno | bloques 477 a 501 |
| Bandas (4) | 156 a 184 cada uno | trozos 473 a 502 |
| Inflado (3) | 260 a 290 cada uno | trabajo 346 a 365 |

Con las colas hondas (abajo), en otra repetición (794 ms), la entrega esperó
hueco en las bandas 155 ms en vez de 281, pero la pared no bajó.

**Lectura.** No hay un eslabón en serie que fije la pared: casi todos los
hilos esperan la mayor parte del tiempo. Lo que manda es el total de CPU
repartido entre 4 núcleos rápidos y 6 de eficiencia. `teseo_m114` con 1 hilo
gasta 26,8 G de instrucciones y 1,77 s de CPU; con 10 hilos, 30,3 G y 2,18 s.
Es una inferencia: no se ha podido medir con la máquina libre.

## Lo que se probó y se quitó

Colas de bandas de 4 a 8, cola de bloques de 3 a 6 MiB y de 8 a 12 bloques, e
inflado por delante de 8 a 12 MiB. Turnos alternos contra `teseo_m116`
(mínimo / mediana en ms):

| Tanda | `out186` base | `out186` cambio | `outn1` base | `outn1` cambio |
|---|---|---|---|---|
| 1 (7 turnos) | 919 / 1364 | 1230 / 1527 | 833 / 1427 | 1056 / 1176 |
| 2 (8 turnos) | 1177 / 1406 | 1197 / 1492 | 1078 / 1218 | 962 / 1159 |
| 3 (8 turnos) | 1501 / 1757 | 990 / 1708 | 1857 / 2632 | 1477 / 2475 |
| 4 (8 turnos) | 1874 / 2570 | 1506 / 2058 | 1379 / 1902 | 1483 / 1970 |

Mismas instrucciones (30,1 a 30,6 G), unos 30 MB más de memoria y ningún
mínimo mejor en el conjunto. El dibujo no cambiaba (15 sesiones de `out186`
con 1 y 10 hilos, abismo de `out836` y de `outn1`, byte a byte).

Repartos de hilos (5+4, 3+3) y 2 o 4 hilos de inflado: una sola tanda de 30
turnos, sin diferencia que se distinga del ruido.

## El abismo nuevo (`outn1`)

`main` lo dibuja en flujo (regiones 0, tareas 0), con las mismas
instrucciones que el anterior (30,2 G) y unos 180 MB.

## Lo que queda

Para 0,2 s hay que gastar menos CPU, no mover relevos. Por orden de tamaño:

1. Interpretar (465 ms): perfilar el lector directo.
2. Inflar (460 ms, frente a 306 ms con un hilo): el sobrecoste es la
   decodificación especulativa por trozos y su resolución (85 ms).
3. Dibujar (300 ms).

Antes, repetir la tabla con la máquina libre para confirmar que el límite es
la CPU total.
