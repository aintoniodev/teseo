# `babel`, decimotercera vuelta: textura de celda y recorrido por filas

**Causa medida.** Casi todo el coste era integrar huellas por 16 líneas
(página 1) y, con mucho aumento, bajar el árbol bloque a bloque hasta cada
píxel (página 2: 1,27 G de 3 G aun sin calcular color).

## Qué cambia en `nest`

- `raster.rs`: cada celda se dibuja una vez en 128 columnas, en sumas por filas;
  las reducciones son solo en vertical. La idea de la textura de celda es de
  Galgo y PDFinitivo.
- `area.rs`: las huellas finas se recortan contra las piezas de la celda.
  Sustituye a `line.rs`.
- `eval.rs`: cada fila avanza de golpe mientras la huella siga en las mismas
  casillas; el descenso común a todo un bloque se hace una vez.
- Tablas: 24 nodos por lado de huella (hasta 192); con periodo entero en píxeles
  no se tabulan huellas de menos de 1/8 de celda.

## Cifras (22 de diciembre de 2026, LTO, carga 30)

Semillas 531567867 (`outn5`, 992 px) y 216108563 (`outn6`, 1008 px).

| | base p1 | rama p1 | base p2 | rama p2 |
| --- | --- | --- | --- | --- |
| tiempo (mínimo de 9 alternos) | 12,6 ms | 8,2 ms | 79,5 ms | 30,6 ms |
| CPU | 37 ms | 15 ms | 331 ms | 176 ms |
| instrucciones (`outn5`) | 0,42 G | 0,24 G | 2,96 G | 2,10 G |
| memoria máxima | 15 MB | 21 MB | 16 MB | 25 MB |
| dif `outn5` | 0,2078 | 0,1984 | 0,1755 | 0,1713 |
| dif `outn6` | 0,3085 | 0,2947 | 0,1811 | 0,1805 |

**No se llega** a 2 ms y 7 ms en máquina en reposo (no se ha podido medir en
reposo). En la página 2 quedan sobre todo los nodos de tabla y las huellas que
caen entre casillas, una a una.

## Probado y descartado

| Variante | Resultado en la página 2 |
| --- | --- |
| área exacta sin textura | 5,4 G, igual dif |
| bajar el umbral de parada a 1 celda | dif 0,6–0,9 |
| rejilla de 12 nodos por huella | 1,75 G, dif 0,179 / 0,189 (sube) |
| sin tablas en huellas finas | 3,8 G |
| textura de 256 téxeles | más cara, igual dif |
