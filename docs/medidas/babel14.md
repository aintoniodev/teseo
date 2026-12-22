# `babel`, decimocuarta vuelta: más fidelidad gastada en coste

Presupuesto: diferencia contra la respuesta de la arena de hasta 0,5 en las dos
páginas y las dos semillas.

## Qué cambia en `nest`

- Tablas: 10 nodos por lado de huella (rejilla de 32 a 96).
- `eval.rs`: con periodo no entero, un píxel que cruza como mucho un corte por
  eje se reparte en fórmula cerrada en vez de recortarse.
- `raster.rs`: la textura deja de resolver sus hijos antes (`DETAIL`), dos
  niveles de detalle y tope de texturas por modelo.
- Un hijo muy anisótropo ya no puede colgar la página (ver abajo).

## Cifras (22 de diciembre de 2026, LTO)

Semillas 531567867 (`outn5`, 992 px) y 216108563 (`outn6`, 1008 px).

| | main p1 | babel13 p1 | rama p1 | main p2 | babel13 p2 | rama p2 |
| --- | --- | --- | --- | --- | --- | --- |
| instrucciones (`outn5`) | 0,434 G | 0,239 G | 0,156 G | 2,951 G | 2,098 G | 0,667 G |
| memoria máxima | 15 MB | 21 MB | 17 MB | 16 MB | 25 MB | 17 MB |
| dif `outn5` | 0,2078 | 0,1984 | 0,1934 | 0,1755 | 0,1713 | 0,3440 |
| dif `outn6` | 0,3085 | 0,2947 | 0,2960 | 0,1811 | 0,1805 | 0,3624 |

Tiempo y CPU con carga 60, mínimo y mediana de 9 alternados (`outn5`):

| | main | rama |
| --- | --- | --- |
| p1 tiempo | 10,3 / 18,6 ms | 4,8 / 7,1 ms |
| p1 CPU | 36,9 / 39,9 ms | 9,3 / 11,2 ms |
| p2 tiempo | 147 / 307 ms | 19,5 / 26,6 ms |
| p2 CPU | 321 / 338 ms | 74 / 81 ms |

Los objetivos (8 ms de CPU en la página 1 y 60 ms en la 2) no se dan por
cumplidos: con la máquina tan cargada solo algún mínimo llega.

## Curva de coste y diferencia (página 2, `outn5` / `outn6`, sin LTO)

| Variante | instrucciones | dif |
| --- | --- | --- |
| babel13 | 2,56 G / 2,72 G | 0,171 / 0,181 |
| rejillas gruesas y huellas por 4×4 fracciones | 0,93 G | 0,415 |
| reparto en fórmula cerrada, 8 nodos | 0,77 G / 0,80 G | 0,357 / 0,376 |
| reparto en fórmula cerrada, 10 nodos (elegida) | 0,83 G / 0,87 G | 0,344 / 0,362 |

Descartado: 6 nodos (−0,09 G, dif +0,034); 4 nodos (dif 0,336 ya con la
configuración de partida); parar en 2 celdas en vez de 6 (rompe las pruebas
contra el modelo lento); reparto en fórmula cerrada en la página 1 (dif
0,41 y 0,485 sin ganar nada).

## Hilos en la página 1

| hilos | 1 | 2 | 3 | 4 | 10 |
| --- | --- | --- | --- | --- | --- |
| tiempo (mínimo / mediana, ms) | 9,7 / 14,5 | 8,2 / 10,0 | 5,3 / 8,5 | 4,0 / 7,1 | 4,8 / 7,1 |
| CPU (mínimo / mediana, ms) | 9,4 / 10,9 | 10,0 / 11,0 | 8,5 / 10,1 | 7,8 / 10,2 | 9,3 / 11,2 |

La CPU apenas cambia con los hilos y el tiempo empeora por debajo de 4. No se
toca el reparto. Abrir el fichero cuesta 0,1 ms.

## El modo exacto no sirve de referencia aquí

El modo exacto difiere de la respuesta de la arena en 7,7 / 5,7 (`outn5`) y
8,8 / 6,6 (`outn6`), ya en main. La regla de media ≤ 1 y p99 ≤ 8 contra el modo
exacto no la cumple tampoco la base.

## Hijos anisótropos

Página de 100 × 100 a 700 px con un hijo de /Matrix `[k 0 0 1/k 0 0]`, `k` de
30 a 1e8 y sus inversos. babel13 no terminaba con `k` = 1e5. Ahora todos los
casos tardan menos de 0,5 s y difieren de main en 0,13 de media como mucho (el
0,13 es `k` = 1, sin anisotropía). Con `k` ≥ 3000, main y la rama pintan gris
el interior del cuadrado central, que en modo exacto es negro.
