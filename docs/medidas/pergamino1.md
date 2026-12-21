# Pergamino 1: una página normal en menos de 2 ms

Rama `feat/pergamino-1`, desde 4f816f5. Sesión `singularidad_pergamino` (1000 páginas A3, `out186`), lado 1000 px salvo que se diga otra cosa. Mac de desarrollo con carga de 15 a 45 por otros agentes: las cifras de tiempo son medianas de 9 procesos (`rank/inter.py`), y las de instrucciones, que no dependen de la carga, son de `/usr/bin/time -lp`.

## Qué se cambió

- **Rellenos por acumulación de áreas** (`fast/accum.rs`): los trazados de 12 líneas o más se rasterizan sumando áreas con signo por celda (cobertura exacta en `f32`), no por franjas en `f64`. Emite tramos llenos o con alfa, con la cola hasta el borde derecho de la región.
- **Pintado directo de tramos opacos** (`draw.rs`): un tramo lleno y opaco se escribe como `[r, g, b, 1]` sin pasar por la composición.
- **Recorte rectangular con bordes fraccionarios** (`ClipMask::Frac`): el BBox de la forma compartida cae en 706,97 px y obligaba a una máscara por píxel en cada banda; ahora el recorte es analítico.
- **Conversión a 8 bits** escrita directamente en la salida, y atajo en `emit_clipped` para segmentos dentro de la región.
- **Página pequeña** (`band::is_small_page`, coste estimado de solo rellenos lisos y texto): bandas de 128 filas, cajas de pasos sin hilos y elección medida (`adaptive.rs`) entre un hilo y el reparto. No reconoce el pergamino: cualquier página de rellenos lisos y texto con coste estimado bajo 3,5 ms entra.

## Cifras

`inter.py` con 9 procesos, carga 16 en ese momento:

| | base (m110) | rama | meta |
| --- | --- | --- | --- |
| scroll | 4,38 ms | **1,18 ms** | ≤ 1,4 |
| salto | 4,36 ms | **1,80 ms** | ≤ 5 |
| zoom 4000 px | 20,8 ms | **6,28 ms** | ≤ 10 |

Instrucciones y CPU por página (páginas 2 a 31):

| | instrucciones | CPU, 1 hilo | CPU, todos los hilos |
| --- | --- | --- | --- |
| base | 294 M | 12,0–13,3 ms | 18–21 ms |
| rama | 46,7 M | 2,3–2,7 ms | 4,0–4,7 ms |

Con `slow-wake` y `TESEO_WAKE_DELAY_US` de 5000 y de 2000, scroll sale en **2,8–3,1 ms** (base: 27 ms). `regiones` vale 0 en esa página.

## Lo que no se alcanzó

- **Scroll con despertar lento ≤ 2 ms**: la página pequeña se dibuja en un solo hilo y eso cuesta unos 2,2 ms de dibujo más 0,23 ms de montar, y con la carga de la máquina sale cerca de 3 ms. Hace falta bajar otro 30 %.
- **CPU por página ≤ 3 ms** con todos los hilos: 4,0–4,7 ms. La elección medida prefiere el reparto cuando gana en tiempo, y repartir cuesta CPU extra. Con un hilo sí cumple (2,3–2,7 ms).

## Dónde se va el tiempo (un hilo, 1000 px)

Perfil por muestreo del dibujo, 1900 muestras: `fill_shape` 27 %, conversión e inicio de banda 16 %, `paint_run` 13 %, `process_row_small` 5 % (texto y rellenos pequeños, aún por el rasterizador antiguo), `bzero` 5 %, aplanado 10 %.

## Lo siguiente

1. Fondo opaco: iniciar la banda con el color del primer rectángulo que la cubre, sin `bzero` ni pintado (≈ 10 %).
2. Lienzo de 8 bits para páginas con solo rellenos opacos, sin conversión final.
3. Caché de cobertura de la forma compartida entre páginas (la «cenefa»): clave por objeto, matriz y región. No se hizo: la acumulación ya deja la cenefa en una fracción del coste y la caché añadiría memoria compartida y orden entre hilos.
4. Rellenos de glifos por `fill_shape`, con cuidado con la fidelidad del texto.
