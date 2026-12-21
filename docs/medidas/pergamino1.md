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

## Lo que no se alcanzó

- Scroll ≤ 1,4 ms: con la acumulación correcta el pergamino vuelve a rondar la base. La vía para recuperarlo es resolver por celda, no por fila, las celdas con cruces: con dos cadenas que se cruzan hay cuatro caras con índices k, k+a, k+b, k+a+b, y el área de cada una sale de recortar el cuadrado de la celda con los tramos que la tocan (el índice k se recupera del promedio, que la acumulación sí da exacto). Son unas 1500 celdas por página; hace falta que cada una cueste menos de 100 ns.
- Scroll y CPU con despertar lento y con todos los hilos, como en la primera vuelta.

## Lo siguiente

1. Resolver por celda las celdas sucias (arriba).
2. Fondo opaco: iniciar la banda con el color del primer rectángulo que la cubre, sin `bzero` ni pintado.
3. Lienzo de 8 bits para páginas con solo rellenos opacos.
