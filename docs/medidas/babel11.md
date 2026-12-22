# `babel`, undécima vuelta: cobertura de área

La referencia de la arena pasa a 16×16 muestras por píxel y `corte` 600. En vez
de copiar ese muestreo, `nest` calcula la cobertura:

- un bloque o píxel dentro de una sola casilla baja de nivel o se rellena;
- si la huella del píxel mide al menos 1/16 de celda de ancho, sale de una tabla
  periódica por fase (`leaf.rs`), de 64 a 128 nodos por lado, interpolada;
- si es más fina, se integra con 16 líneas, exactas a lo largo de cada una
  (`line.rs`);
- se deja de bajar cuando el píxel pasa de 6 celdas de lado.

## Cifras (22 de diciembre de 2026, lado 1000, máquina muy cargada)

Semilla 270419836 (`outn2`), contra la referencia de 16×16:

| | dif p1 | dif p2 | instr. p1 | instr. p2 |
| --- | --- | --- | --- | --- |
| `main` | 1,50 | 1,30 | 0,11 G | 0,68 G |
| esta rama | 0,24 | 0,18 | 0,39 G | 3,6 G |

Semilla 551203977 (`outn1`), rama: dif 0,26 (p1) y 0,14 (p2), con 0,49 G y
2,8 G. Conformidad: 42/52, como la base.

**No se cumplen** el coste (el doble de `main`) ni dif ≤ 0,2 en la página 1.
Sin comprobar: una tercera semilla, el despertar lento, `out186` y los tiempos
con LTO.

## Lo medido antes de elegir

| Variante | dif p1 / p2 | instr. p1 / p2 |
| --- | --- | --- |
| tabla solo si la huella es ≥ 1/7 de celda de lado (lo demás, integrado) | 0,21 / 0,16 | 0,28 G / 6,8 G |
| elegida (64–128 nodos, 16 líneas) | 0,25 / 0,19 | 0,36 G / 3,3 G |
| 48–96 nodos, 16 líneas | 0,28 / 0,22 | 0,30 G / 2,6 G |
| 48–96 nodos, 8 líneas | 0,35 / 0,27 | 0,22 G / 1,5 G |

La variante fina es usar la tabla solo con huellas de 1/7 de celda o más. El coste que queda está
en integrar los píxeles de borde y en los nodos de las tablas del nivel donde
la celda mide unos 10 px.

## Babel 12: huellas alargadas y hostiles

- Un lado de huella de más de 64 celdas, o coordenadas a más de 10^12 baldosas,
  dan el color medio: antes una `/Matrix` hostil colgaba el dibujo.
- El número de líneas sale del lado que reparten, y la tabla exige ancho (no
  área) de 1/16 de celda.
- El valor de una tabla depende solo de su clave: con más de 256, el dibujo ya
  no cambia según el orden de los hilos.
- En `out186` la dif contra la referencia vieja (4×4, `corte` 60) es 1,52 (p1) y
  1,38 (p2); `40eed53` daba 0. Viene del modelo nuevo de Babel 11.
