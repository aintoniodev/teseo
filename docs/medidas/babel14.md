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

## Cifras (23 de diciembre de 2026, LTO)

Semillas 531567867 (`outn5`, 992 px) y 216108563 (`outn6`, 1008 px). Base:
`integra/mejores2` (21b3178).

| | base | rama |
| --- | --- | --- |
| instrucciones `outn5` p1 / p2 | 0,428 / 2,939 G | 0,220 / 1,113 G |
| instrucciones `outn6` p1 / p2 | 0,424 / 3,193 G | 0,221 / 1,226 G |
| memoria máxima | 15 a 17 MB | 17 a 18 MB |
| dif `outn5` p1 / p2 | 0,2064 / 0,1732 | 0,2015 / 0,1911 |
| dif `outn6` p1 / p2 | 0,3060 / 0,1770 | 0,3056 / 0,2041 |

Tiempo y CPU con carga 32, mínimo y mediana de 9 alternados (`outn5`):

| | base | rama |
| --- | --- | --- |
| p1 tiempo | 10,3 / 14,7 ms | 6,2 / 8,4 ms |
| p1 CPU | 38,2 / 41,1 ms | 13,8 / 16,1 ms |
| p2 tiempo | 44,1 / 72,1 ms | 18,7 / 24,1 ms |
| p2 CPU | 309 / 328 ms | 104 / 111 ms |

No se llega a los objetivos (8 ms de CPU en la página 1 y 60 ms en la 2).

## Textura contra un modelo lento

Pruebas con semilla fija (`tests_texture.rs`). Hijos al azar, con huellas
alargadas hasta 40:1, giros, sesgo, rayas finas y dos niveles de anidado, contra
la media exacta del área:

| semilla | media | p99 | máximo |
| --- | --- | --- | --- |
| 2026 | 0,40 | 2,7 | 6,5 |
| 7 | 0,47 | 3,5 | 17,1 |
| 991 | 0,43 | 3,5 | 22,5 |

La regla de parada (una celda es su media si el píxel pasa de 36 celdas) no
sirve de referencia: con la semilla 7 daba p99 16 porque el dibujo resuelve
nietos que ella da por su media.

La textura se descarta si la huella mide menos de `min(TEXELS, span * alto)`
filas, o lo mismo en columnas. Sin esto, una huella aplastada sobre rayas daba
hasta 41 niveles de error.

Aplanar por error (contraste × periodo / píxel) no sirve aquí: los hijos de
`babel` miden 0,1 celdas con contraste 255, y la cota sale en unos 51 niveles.

## Reparto en fórmula cerrada: quitado

Ahorraba instrucciones en la página 2, pero costaba `4^niveles` por píxel, daba
gris en esquinas giradas y coloreaba cada hijo con el píxel entero.

## Coste

Por píxel: la bajada sigue un solo hijo por nivel y solo el recorte ramifica,
con 4096 unidades. Cada baldosa cuesta `1 + piezas / 16`, contando las que se
miran: en una celda de más de 256 piezas, si la huella toca pocas casillas, se
buscan por los cortes (`pieces.rs`). Construir texturas va aparte: cada una
tiene 2^19 unidades y se intenta una vez. Pedir la de un hijo puede pedir la del
nieto hasta el fondo (con áreas entre 1/576 y 1/128 de la madre), con los topes
de 128 niveles y 384 texturas.

Modelos hostiles a 992 px, con carga 48:

| modelo | tiempo |
| --- | --- |
| cadenas de 130 y 300 niveles | 0,4 a 0,5 s |
| 4 cuadrantes, 128 niveles | 7,6 s (19 s CPU) |
| hijo de 255×255 cortes, escala 0,3 | 0,15 s (antes 11 a 12 s) |
| el mismo, escalas 0,05 a 0,0003 | 0,4 a 4,9 s (antes hasta 59 s) |

### Quién acertaba en el hijo de 255×255

int5. El tablero tiene respuesta analítica: contra el área exacta a 992 px, int5
daba p99 5 y la rama p99 49 (máximo 128). Se cobraban las 65.025 piezas por
baldosa y, tras dos consultas a texturas, el píxel salía con la media, en gris.
Cobrando las que se miran queda en p99 6 (máximo 14). Con `--exact` los dos
binarios daban lo mismo.

Ya estaban en main y no se tocan: `pieces()` es cuadrática en las casillas y
`uniform` recorre todas las casillas que toca un rectángulo.

## Hijos anisótropos

Un hijo con /Matrix `[k 0 0 1/k 0 0]` alarga su huella sin límite. La textura
acota filas y vueltas y, si la huella cruza demasiados periodos en vertical,
usa la media de cada columna.

## El modo exacto no sirve de referencia aquí

El modo exacto difiere de la respuesta de la arena en 7,7 / 5,7 (`outn5`) y
8,8 / 6,6 (`outn6`), ya en main.
