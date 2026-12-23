# `babel`, decimoquinta vuelta: celdas con polígonos y curvas

Desde los gemelos, cada celda lleva en el mismo trazado que la torre un disco
(cuatro Bézier) y un triángulo. `nest` solo admitía rectángulos, y el camino
general acababa en «la escena expandida supera 50 millones de operaciones».

## Qué hace

- `shapes.rs`: rellenos de color o de mosaico con cualquier contorno, par-impar
  o no nulo. La celda se corta en franjas en cada vértice y cruce; las casillas
  que atraviesa un borde inclinado guardan sus trapecios (una caja y hasta dos
  rectas). El color medio es el área exacta de esos trapecios.
- Las curvas se aplanan con error menor que 1/160 de píxel al tamaño en que se
  ve cada mosaico (`scales.rs`), redondeado a potencias de dos y entre 8 y
  2048 px de celda.
- La geometría se calcula una vez y la comparten las celdas que la repiten.
- Un píxel cuya huella cabe en un trapecio no se integra: se rellena o baja al
  hijo, como con rectángulos.
- Las celdas de solo rectángulos siguen por el código de antes.

No se admite todavía: trazos que no sean de rectángulo, texto, imágenes,
transparencia ni recortes dentro de la celda.

## Cifras (23 de diciembre de 2026, LTO, máquina con carga 45 a 80)

Semillas 752963560 (`outg7`, 992 px) y 583182623 (`outg8`, 1008 px), contra la
respuesta de la arena:

| | dif | p99 | máx. | instr. | CPU |
| --- | --- | --- | --- | --- | --- |
| `outg7` p1 | 0,32 | 3 | 6 | 0,52 G | 0,05 s |
| `outg7` p2 | 0,22 | 2 | 9 | 3,31 G | 0,35 s |
| `outg8` p1 | 0,45 | 5 | 12 | 0,51 G | 0,04 s |
| `outg8` p2 | 0,25 | 3 | 12 | 3,72 G | 0,39 s |

La página 1 tarda 21 a 54 ms. **El objetivo de 60 ms en la página 2 no queda
demostrado**: su mejor pared medida es 64 ms y con carga 48 sube a 140-330 ms.
100 vueltas de cada página y 1, 2, 3 y 10 hilos dan una sola huella.
Conformidad, 56/56.

El `babel` anterior (`outn5`, `outn6`, a 700, 992, 1000 y 1008 px) da los mismos
bytes con entre un 1 y un 4,5 % más de instrucciones que la base (`434108f`).
Una página de lunares sin anidar cuesta lo mismo: 0,357 G contra 0,358 G.

Tras la segunda revisión, las mismas sesiones dan los mismos bytes con 0,48 a
0,52 G en la página 1 y 3,55 y 3,94 G en la 2 (un 7 % más que antes de ella;
cerca de la mitad, por los bloques de 64 px).

## Qué pesa

La página 2 gasta casi todo en integrar píxeles de borde de celdas grandes:
recortar polígonos contra los trapecios y sus hijos. Engrosar la cuadrícula de
64 a 16 partes bajó de 4,4 a 3,5 G.

## Límites

- 4096 bordes y 256 capas por celda; 2^14 trapecios por celda; 128 MiB de
  formas en el modelo, contando la caché y sus claves; 2^24 operaciones de
  descomposición. Pasado un tope, camino general.
- Una curva que pediría más de 768 trozos se rechaza. Se aplana con 256 como
  mucho; en el peor caso aceptado el error medido es 0,05 px.
- Un píxel de una celda con figuras en ella o en sus descendientes gasta hasta
  ocho veces `PIXEL_WORK`, y su textura, cuatro veces `TEXTURE_WORK`.
- Además comparte con su tramo de 64 píxeles de fila una parte de `PAGE_WORK`
  (ver abajo).
- Un mosaico reescalado por un XObject que no se vea desde sus `Do` usa la
  escala mínima de aplanado que le toque.

## El error contra el modelo lento

La prueba con dos niveles de hijos (`tests_shapes.rs`) llegó a dar 3,7 de media
y p99 25 en celdas de 31 px. Medido, eran dos causas:

- El modelo lento muestreaba poco: con 12 muestras por eje la vista a 0,8 daba
  1,34 y con 48, 0,38. Ahora usa 32.
- Las texturas de las celdas con figuras agotaban su presupuesto (piden 915.000
  unidades) y el de los píxeles no llegaba (mediana 15.000, máximo 88.000).

Ni el tope de vértices ni `STOP_AREA` intervenían. Ahora: un nivel, media hasta
0,4 y p99 hasta 2,0; dos, hasta 0,7 y 3,4.

## Peor página (992 px)

Tres niveles de 12 a 30 discos y una huella larga y estrecha, que se recorta
píxel a píxel. Sin tope de página, tres de cuatro pasaban de 100 s de reloj y
160 s de CPU sin terminar. Con `PAGE_WORK` (2^26 · 3, repartido entre los
píxeles; el tramo no baja de 16.384 ni pasa de 786.432):

| Hostil | CPU | instr. |
| --- | --- | --- |
| 12 discos, 40×0,05 celdas | 18 s | 222 G |
| 30 discos, 40×0,05 celdas | 29 a 31 s | 315 G |
| 12 discos, 0,3×0,003 celdas | 17 a 18 s | 207 G |
| 12 discos, 3×0,5 celdas (tablas) | 0,2 s | 1 G |

Misma huella con 1 hilo y con todos. `babel` gasta como mucho 7.840 unidades
por tramo. **Una página densa y legítima de figuras anidadas también se
recorta**: las vistas de la prueba piden hasta 700.000 por tramo y solo lo
tienen en páginas pequeñas; a página entera pesarían su color medio en parte
de cada tramo. Los nodos de las tablas no gastan del tramo.

## Hostiles de la primera entrega (992 px)

Treinta agujas cruzadas o cuarenta círculos por celda en 120 niveles no se
compilan y fallan en menos de 0,2 s, como en la base. Sin los topes, el primero
pasaba de 60 s y 1 GB. Tres círculos por celda, que la base rechaza, se dibujan
en 0,1 a 1 s. Una celda anidada con 100.000 rellenos de 32 curvas pasa de 90 s
tanto en la base como aquí, con la misma memoria (260 a 280 MB).

## El camino general

Sigue dando error con un mosaico anidado hondo que `nest` rechace. Resolver ahí
con su color medio un nivel menor que el píxel pide calcular la media de una
celda cualquiera; no entra en este encargo.
