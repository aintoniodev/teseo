# Abismo 22: los anillos girados

Con la rejilla girada, 2,48 M de los 2,48 M de anillos de `outg7` a 992 px son
trazos finísimos (ancho de centésimas de subcelda, lado de medio a un píxel):
unos 10 M de segmentos. Cada anillo calculaba la matriz a subpíxeles y dos
`hypot`; cada lado, otro `hypot`, el recorte a la banda y una comprobación de
banda por subcelda. Cada cuadrilátero era un contorno de 68 puntos (1 KB).

## Qué cambia

- Lo que comparten los anillos de una rejilla se calcula una vez (`Rings`).
- Un anillo que cae entero en la banda, con dos subceldas de margen, recorre
  sus lados sin recortarlos ni comprobar cada subcelda.
- El largo de cada lado es `sqrt`, no `hypot`: recortado a la banda no desborda.
- Los cuadriláteros son cuatro puntos.

El orden de las sumas en el lote es el de antes: mismo dibujo.

## Cifras (`main` 8bd014f7 frente a la rama, LTO, 992 px)

| | Instrucciones, 1 hilo | Instrucciones, 10 hilos | CPU, 10 hilos |
|---|---|---|---|
| `outg7` (girado) | 33,91 → 31,60 G | 37,28 → 34,91 G | 2,89 → 2,63 s |
| `outg8` (girado) | 33,89 → 31,89 G | 37,19 → 34,93 G | 2,88 → 2,67 s |
| `outn5` (recto) | 29,41 → 29,37 G | 32,33 → 32,31 G | 2,34 → 2,38 s |

CPU de una sola medida con la máquina muy cargada: orientativa.

## Comprobado

- Mismos bytes que `main` en el abismo de `outg7`, `outg8`, `outn5` y `outn6`
  a 700, 992, 1000 y 1008 px con 1, 2, 3 y 10 hilos (64 de 64).
- 100 vueltas de `outg7` con una sola huella, la de `main`.
- `--features slow-wake` con 0, 2000 y 5000 µs: mismos bytes (binario sin LTO,
  sin comparar tiempos).

## Lo que queda

El girado gasta todavía 2,2 G más que el recto (31,60 frente a 29,37). No se ha
vuelto a separar por pintado con LTO. Siguiente paso: hacerlo, y en los anillos
mirar el recorrido de `walk` (cuatro divisiones por lado y una marca de píxel
por subcelda). `flush_batch` pesa parecido en girado y recto.

No se probó NEON ni reutilizar aristas entre anillos: cambian de posición y el
orden de las sumas tiene que seguir siendo el mismo.

## Segunda vuelta: por ciclos

Con instrucciones solas no se decide: esta vuelta quita un 5 % y el efecto en
ciclos es parecido solo en el plano girado.

### Reparto por pintado (LTO, 1 hilo, 992 px, sobre 96e1f226)

Lo que desaparece al quitar cada pintado:

| | `outg7` | `outn5` | Objetos en `outg7` |
|---|---|---|---|
| Anillos | 4,15 G instr. (≈ 1,3 G ciclos) | 2,03 G | 1,2 M dentro de su banda y 1,28 M visitas fuera o a medias |
| Rótulos | 2,86 G (≈ 0,8) | 1,76 G | 1,32 M series, 14,0 M glifos |
| Letra diminuta | 1,91 G (≈ 0,5) | 1,46 G | 0,79 M glifos, 5,05 M celdas |
| Glifos grandes | 0,70 G | 0,44 G | 12 k, ninguno acierta en la caché |
| Rellenos | 2,78 G (≈ 0,7) | 2,45 G | 1,09 M |

Los ciclos son medianas de siete con la máquina cargada (±0,3 G).

### Qué cambia

- Los anillos cuyos cuatro puntos quedan al mismo lado de la banda no se
  recorren: las filas de una rejilla girada se reparten a todas las bandas que
  cruzan.
- Dentro de la banda el lote se escribe con sus rebanadas a mano.
- Las motas no llaman a la rutina de ventana; esta salta los píxeles vacíos.
- Un `hypot` menos por serie girada; `GlyphBBoxes::area` incrustada.

### Ciclos (mínimo de 25, 1 hilo, LTO)

| | 96e1f226 | rama |
|---|---|---|
| `outg7` | 6,92 G | 6,57 G |
| `outg8` | 6,71 G | 6,36 G |
| `outn5` | 5,62 G | 5,70 G |

### Lo que queda

- Las cuatro divisiones por lado no se han tocado: son una instrucción cada una
  y el recorrido ya sale sin saltos salvo el de fin de lado.
- Saltos mal predichos y dependencias entre lados: sin medir.
- El recto no gana.

## Tercera vuelta: lados solapados y caché de glifos

### Anillos: qué frenaba

Banco suelto con el recorrido y el depósito sobre anillos girados del tamaño de
los de la arena (ciclos relativos, mismos bits salvo donde se dice):

| Variante | Frente al recorrido de 42504ca2 |
|---|---|
| Cuatro lados preparados antes de recorrer | −20 a −35 % |
| Inversas por rejilla en vez de dividir | −20 a −30 % (no exacto por construcción) |
| Cociente y paso exactos por `fma` desde la inversa | parecido a las inversas |
| Preparación en arrays de cuatro, sin más | −12 % |
| Pasos en bloques de 2 a 8 sin salto por celda | +20 a +80 % |
| Marca de píxel sin saltos | +25 a +45 % |

Cada lado esperaba a que el bucle del anterior terminase para empezar sus dos
divisiones por eje y su raíz. Preparados los cuatro antes, se solapan: las
mismas operaciones en otro orden, sin `unsafe` ni inversas.

### Glifos grandes: por qué no acertaban

`GlyphCache` derivaba `Default`, así que su tope era cero en el `Worker` de
subpíxel y no guardaba nada. La posición no tiene que ver: la clave es el glifo
y la parte lineal de la matriz. Con tope, en `outg7` y `outg8` aciertan unos
11 800 de 12 000 usos, con menos de 20 KB guardados por hilo. En una página con
muchas matrices distintas puede llegar a los 8 MB por hilo de pintado, el mismo
tope que ya tenía el camino de bandas.

### Ciclos (LTO, mínimo de 25 salvo la última, contra 42504ca2)

| | 1 hilo, por pasada | 10 hilos (mínimo de 15) |
|---|---|---|
| `outg7` | −6,7 %, −7,6 % | −1,6 % |
| `outg8` | −2,7 %, +0,7 %, −5,7 % (40) | −0,7 % |
| `outn5` | +0,5 %, +1,2 % | |

Con la máquina a carga 30 a 45, la misma comparación varía varios puntos.
Solo los anillos, sin la caché: −2,8 % (`outg7`) y −4,8 % (`outg8`).

### Letra diminuta

No se ha cambiado. Son 5 M de motas independientes entre sí; no se encontró
trabajo repetido que quitar sin cambiar bits, y no se midieron variantes.
