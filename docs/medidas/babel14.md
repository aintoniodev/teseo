# `babel`, decimocuarta vuelta: más fidelidad gastada en coste

Presupuesto: diferencia contra la respuesta de la arena de hasta 0,5 en las dos
páginas y las dos semillas.

## Qué cambia en `nest`

- Tablas: 10 nodos por lado de huella (rejilla de 32 a 96).
- `raster.rs`: la textura deja de resolver sus hijos antes (`DETAIL`), dos
  niveles de detalle y texturas solo para las 192 celdas más cercanas a las que
  no son hijas de ninguna, decididas al compilar.
- `area.rs`: cada recorte tiene un trabajo máximo (`PIXEL_WORK`, `TEXEL_WORK`).
- `model.rs`: el límite de 128 niveles cuenta la altura real de cada celda.

## Cifras (22 de diciembre de 2026, LTO)

Semillas 531567867 (`outn5`, 992 px) y 216108563 (`outn6`, 1008 px).

| | main p1 | rama p1 | main p2 | babel13 p2 | rama p2 |
| --- | --- | --- | --- | --- | --- |
| instrucciones (`outn5`) | 0,434 G | 0,157 G | 2,951 G | 2,098 G | 1,009 G |
| instrucciones (`outn6`) | 0,425 G | 0,156 G | 3,197 G | 2,229 G | 1,106 G |
| memoria máxima (`outn5`) | 15 MB | 17 MB | 16 MB | 25 MB | 18 MB |
| dif `outn5` | 0,2078 | 0,1934 | 0,1755 | 0,1713 | 0,1865 |
| dif `outn6` | 0,3085 | 0,2960 | 0,1811 | 0,1805 | 0,1948 |

Tiempo y CPU con carga 30, mínimo y mediana de 9 alternados (`outn5`):

| | main | rama |
| --- | --- | --- |
| p1 tiempo | 11,2 / 14,1 ms | 4,3 / 6,5 ms |
| p1 CPU | 40,1 / 41,1 ms | 9,7 / 10,7 ms |
| p2 tiempo | 59,2 / 70,3 ms | 15,9 / 21,2 ms |
| p2 CPU | 317 / 332 ms | 95 / 101 ms |

No se llega a los objetivos (8 ms de CPU en la página 1 y 60 ms en la 2).

## Reparto en fórmula cerrada: quitado

Repartir el píxel entre casillas sin recortar ahorraba un 35 % de las
instrucciones de la página 2 (0,66 G frente a 1,01 G), pero costaba `4^niveles`
por píxel con hijos en los cuatro cuadrantes, daba gris en las esquinas con la
huella girada y coloreaba cada hijo con el píxel entero (63 niveles de error en
un borde hecho a propósito). Quitado, la diferencia de la página 2 baja de
0,344 / 0,362 a 0,187 / 0,195. Restringirlo a los casos exactos salía más caro
que no tenerlo.

## Coste por píxel

La bajada sigue un solo hijo por nivel. Solo el recorte ramifica por hijo, con
un tope de 4096 unidades de trabajo: sin él, patrones desplazados que parten
cada trozo en cuatro no acababan.

## Hijos anisótropos

Un hijo con /Matrix `[k 0 0 1/k 0 0]` alarga su huella sin límite. La textura
acota filas y vueltas y, si la huella cruza demasiados periodos en vertical,
usa la media de cada columna.

## Lo que aplana la textura

Con un píxel de 0,24 celdas y un hijo de 0,2: 5,8 niveles en el peor píxel y 1,3
de media contra el recorte exacto.

## El modo exacto no sirve de referencia aquí

El modo exacto difiere de la respuesta de la arena en 7,7 / 5,7 (`outn5`) y
8,8 / 6,6 (`outn6`), ya en main.
