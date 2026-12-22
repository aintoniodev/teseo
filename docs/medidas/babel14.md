# `babel`, decimocuarta vuelta: más fidelidad gastada en coste

Presupuesto: diferencia contra la respuesta de la arena de hasta 0,5 en las dos
páginas y las dos semillas.

## Qué cambia en `nest`

- Tablas: 10 nodos por lado de huella (rejilla de 32 a 96). Con huellas de 1/16
  de celda manda el tope y quedan unos 6.
- `raster.rs`: dos niveles de detalle. Cada uno aplana solo lo que también
  aplanaría su píxel más pequeño, y la textura de un hijo solo se usa cerca del
  píxel para el que se dibuja. Texturas para 192 celdas, decididas al compilar.
- `area.rs`: trabajo máximo por píxel (`PIXEL_WORK`) y por textura
  (`TEXTURE_WORK`). Una textura que lo agota se descarta.
- `model.rs`: el límite de 128 niveles cuenta la altura real de cada celda.

## Cifras (22 de diciembre de 2026, LTO)

Semillas 531567867 (`outn5`, 992 px) y 216108563 (`outn6`, 1008 px).

| | main p1 | rama p1 | main p2 | rama p2 |
| --- | --- | --- | --- | --- |
| instrucciones (`outn5`) | 0,422 G | 0,234 G | 2,941 G | 1,112 G |
| instrucciones (`outn6`) | 0,427 G | 0,226 G | 3,189 G | 1,220 G |
| memoria máxima (`outn5`) | 15 MB | 16 MB | 16 MB | 17 MB |
| dif `outn5` | 0,2078 | 0,2015 | 0,1755 | 0,1911 |
| dif `outn6` | 0,3085 | 0,3057 | 0,1811 | 0,2043 |

Tiempo y CPU con carga 14 a 26, mínimo y mediana de 9 alternados (`outn5`):

| | main | rama |
| --- | --- | --- |
| p1 tiempo | 12,1 / 16,6 ms | 7,5 / 10,5 ms |
| p1 CPU | 36,7 / 44,1 ms | 13,5 / 16,5 ms |
| p2 tiempo | 51,2 / 62,0 ms | 16,2 / 21,7 ms |
| p2 CPU | 310 / 326 ms | 105 / 111 ms |

No se llega a los objetivos (8 ms de CPU en la página 1 y 60 ms en la 2).

## Textura contra un modelo lento

Prueba con semilla fija (`tests_texture.rs`): hijos de 0,05 a 1 celda,
contraste máximo, píxeles de los dos niveles, con fases y giros. Media 0,90
niveles, p99 6,9 y máximo 13,9. Son los casos probados, no una cota: el resto de
error es el tamaño de la fila de la textura.

Aplanar por error (contraste × periodo / píxel) no sirve aquí: los hijos de
`babel` miden 0,1 celdas con contraste 255, y la cota sale en unos 51 niveles.

## Reparto en fórmula cerrada: quitado

Ahorraba instrucciones en la página 2, pero costaba `4^niveles` por píxel, daba
gris en esquinas giradas y coloreaba cada hijo con el píxel entero.

## Coste

Por píxel: la bajada sigue un solo hijo por nivel y solo el recorte ramifica,
con 4096 unidades. Construir texturas va aparte: cada una tiene 2^19 unidades y
se intenta una vez; un modelo hostil puede pedir 384, que son segundos (no
medido).

Ya estaban en main y no se tocan: `pieces()` es cuadrática en las casillas y
`uniform` recorre todas las casillas que toca un rectángulo.

## Hijos anisótropos

Un hijo con /Matrix `[k 0 0 1/k 0 0]` alarga su huella sin límite. La textura
acota filas y vueltas y, si la huella cruza demasiados periodos en vertical,
usa la media de cada columna.

## El modo exacto no sirve de referencia aquí

El modo exacto difiere de la respuesta de la arena en 7,7 / 5,7 (`outn5`) y
8,8 / 6,6 (`outn6`), ya en main.
