# Pergamino 1: una página normal en menos de 2 ms

Rama `feat/pergamino-1`, desde 4f816f5. Sesión `singularidad_pergamino` (1000 páginas A3, `out186`), lado 1000 px salvo que se diga otra cosa. Mac de desarrollo con carga de 15 a 45 por otros agentes: las cifras de tiempo son medianas de 9 procesos (`rank/inter.py`), y las de instrucciones, que no dependen de la carga, son de `/usr/bin/time -lp`.

## Qué se cambió

- **Rellenos por acumulación de áreas** (`fast/accum.rs`): los trazados de 12 líneas o más se rasterizan sumando áreas con signo por celda (cobertura exacta en `f32`), no por franjas en `f64`. Emite tramos llenos o con alfa, con la cola hasta el borde derecho de la región.
- **Pintado directo de tramos opacos** (`draw.rs`): un tramo lleno y opaco se escribe como `[r, g, b, 1]` sin pasar por la composición.
- **Recorte rectangular con bordes fraccionarios** (`ClipMask::Frac`): el BBox de la forma compartida cae en 706,97 px y obligaba a una máscara por píxel en cada banda; ahora el recorte es analítico.
- **Conversión a 8 bits** escrita directamente en la salida, y atajo en `emit_clipped` para segmentos dentro de la región.
- **Página pequeña** (`band::is_small_page`, coste estimado de solo rellenos lisos y texto): bandas de 128 filas, cajas de pasos sin hilos y elección medida (`adaptive.rs`) entre un hilo y el reparto. No reconoce el pergamino: cualquier página de rellenos lisos y texto con coste estimado bajo 3,5 ms entra.

## Corrección de la acumulación (segunda vuelta)

La acumulación da el promedio del índice de giro de cada píxel, y eso solo es la cobertura si dentro del píxel el índice toma dos valores consecutivos. Ahora cada celda guarda el primer y el último tramo que la tocó, y vale si los tramos forman una sola tirada de tramos consecutivos de una cadena (el cierre con el primero cuenta como consecutivo; las verticales sobre el borde entre celdas no cuentan como toque). Las filas con alguna celda que no cumple se dibujan con el rasterizador exacto, por tiradas de filas; si más de tres quintos de las filas o más de 64 tiradas quedan sucias, toda la figura va al exacto. El cuadro degenerado (todas las verticales en x = 0) ya no devuelve una cobertura vacía.

## Cifras (después de la corrección, con Babel 10 fusionado)

`inter.py`, 9 procesos, carga 14–16:

| | base (m111) | rama | meta |
| --- | --- | --- | --- |
| scroll | 2,80 ms | 2,74 ms | ≤ 1,4 (**no**) |
| salto | 3,26 ms | 3,72 ms | ≤ 5 |
| zoom 4000 px | 19,0 ms | 7,66 ms | ≤ 10 |

Instrucciones por página, un hilo: base 294 M, rama 129 M (antes de la corrección, 46,7 M). La comprobación de las celdas cuesta unos 11 M (58,4 M con las filas sucias sin repintar); el resto son las filas sucias por el exacto: un rosetón de 80 curvas tiene unas 100 celdas donde se cruzan los pétalos, y marcan del 35 al 55 % de sus filas.

Con `slow-wake`, scroll 12,2 ms (5000 µs) y 8,2 ms (2000 µs), frente a 27,9 y 14,0 de la base.

## Tercera vuelta: celdas con cruces, una a una

Las celdas con más de una tirada de tramos se resuelven solas (`accum/cell.rs`): los tramos recortados a la celda, franjas horizontales y el número de vueltas de partida sacado del promedio (con la comprobación del entero a menos de 0,001; si falla, la fila va al exacto). Con la rama `feat/pergamino-1c` (sobre `d2c6145`) se corrigieron dos huecos de la corrección de la segunda vuelta que los 200 polígonos al azar destaparon (la prueba que dejó el delegado anterior tragaba los fallos con `catch_unwind`; casi todos los polígonos fallaban):

- Una tirada de tres o más tramos consecutivos puede cruzarse consigo misma dentro de la celda. Ahora, al emitir, se mira si dos tramos no consecutivos de la tirada se tocan.
- Dos tramos consecutivos cuyo vértice común cae **fuera** de la celda no son un solo trozo de contorno sino dos (una punta fina): pueden dar tres valores del número de vueltas y el promedio se cancela. Ahora esa celda se resuelve suelta. En el pergamino son ~1000 de las ~2800 celdas resueltas por página (las puntas de los pétalos).

Con 5000 polígonos al azar (no solo los 200 de la prueba) no queda ningún fallo.

### Cifras (cargas de 15 a 100: fíate de las instrucciones)

Instrucciones por página del pergamino, un hilo (`/usr/bin/time -lp`, 41 páginas menos 1): base 292,6 M, rama 68,2 M (antes de la corrección 46,7 M; con la corrección, sin resolver por celda, 129 M). **No llega a 60 M.**

Desglose de esas 68 M (muestreo de `sample`, un hilo, 600 páginas): acumulación, marcado, emisión y comprobación de tiradas (`fill_shape`) 28,6 %, ≈19 M; resolución de celdas sueltas (`resolve_runs`/`cell::coverage`) 17,7 %, ≈12 M (≈2800 celdas por página, ≈4300 instrucciones cada una; 1800 con dos tiradas y 1015 con vértice fuera); filas al exacto: 1 en las 3 páginas medidas (≈0); pintado de tramos 5,5 %, bandas y composición ~15 %, aplanado 6 %, el resto es entrada/salida del PPM y el intérprete.

`inter_alt.py` (9 rondas alternas, carga 35–40 al medir):

| | base (m111) mín / mediana | rama mín / mediana |
| --- | --- | --- |
| scroll | 3,67 / 4,20 ms | 2,57 / 2,64 |
| salto | 3,49 / 4,45 | 3,12 / 3,63 |
| zoom 4000 px | 20,5 / 27,2 | 6,0 / 8,7 |

(Con la máquina casi vacía la base da scroll 2,22 / 2,61; la rama mide ≈0,65 veces la base en los mismos turnos, es decir, ≈1,5 ms de mínimo, no 1,4.) Con despertar lento (9 turnos alternos, mediana de scroll): 5000 µs, base 31,6 ms, rama 8,6; 2000 µs, base 15,7, rama 8,0.

A 4000 px la base dibuja mal 30 píxeles seguidos en el borde derecho (fila 2764); la rama coincide con el modo exacto.

### Lo que falta para 1,4 ms

Quedan ≈8 M de instrucciones por encima de 60 M. Lo más rentable: (1) abaratar `cell::coverage` (≈4300 instrucciones por celda; el barrido por franjas recorre todos los tramos en cada franja); (2) no resolver las puntas con vértice fuera cuando las dos ramas cruzan la celda de arriba abajo (solo hay dos valores); (3) fondo opaco sin `bzero` (punto 2 de «Lo siguiente»).

## Lo que no se alcanzó

- Scroll ≤ 1,4 ms: con la acumulación correcta el pergamino vuelve a rondar la base. La vía para recuperarlo es resolver por celda, no por fila, las celdas con cruces: con dos cadenas que se cruzan hay cuatro caras con índices k, k+a, k+b, k+a+b, y el área de cada una sale de recortar el cuadrado de la celda con los tramos que la tocan (el índice k se recupera del promedio, que la acumulación sí da exacto). Son unas 1500 celdas por página; hace falta que cada una cueste menos de 100 ns.
- Scroll y CPU con despertar lento y con todos los hilos, como en la primera vuelta.

## Lo siguiente

1. Resolver por celda las celdas sucias (arriba).
2. Fondo opaco: iniciar la banda con el color del primer rectángulo que la cubre, sin `bzero` ni pintado.
3. Lienzo de 8 bits para páginas con solo rellenos opacos.

## Cuarta vuelta: la x de cada fila, sin deriva

Rama `feat/pergamino-1d`. `Accum::line` acumulaba la x en `f32` fila a fila; ahora cada fila la calcula desde el inicio del tramo en `f64`. La x es relativa a la rejilla (empieza en el borde izquierdo de la figura), no a la región: el error solo asomaba en figuras anchas. Prueba: `near_vertical_edge_far_from_the_origin_in_a_tall_band` (bandas de 128 filas, x ≈ 1500, 3000 y 30 000, contra el exacto, a un nivel). `compute_clip_mask` pasa a delegar en `rasterize_clip`.

Binario sin LTO, máquina con carga de 35 a 60 (sin tiempos):

- Instrucciones por página, un hilo (41 páginas menos 1): `out186` base (m116) 293,6 M, rama 68,4 M; `outn2` (dibujo por semilla) base 292,4 M, rama 68,7 M. La ruta rápida salta y el arreglo casi no cuesta. **Sigue sin llegar a 60 M.**
- `outn2`, páginas 1 a 12 a 1000 px: máximo 1 respecto a la base (de 10 a 29 píxeles distintos), igual byte a byte con 1 hilo y con todos. Páginas 1 a 3 contra el modo exacto: dif 0,025 a 0,030, p99 1, como la base.
- A 4000 px, página 1: `outn2` dif 0,0061 contra el exacto (como la base). `out186` fila 2764: la base se aparta 146 niveles del exacto en 12 píxeles; la rama, 7 como mucho y ninguno pasa de 8.

No se ha trabajado la velocidad del punto 3.
