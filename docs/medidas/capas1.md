# Capas 1: una ruta rápida es una capa, no la escena entera

Rama `feat/capas-1`, base `4f816f5`. Mac de desarrollo (M5, 10 núcleos) con carga de 20 a 70 por otros agentes: los milisegundos bailan, las instrucciones (`/usr/bin/time -lp`) no.

## Qué hace

`src/render/fast/layers.rs` parte las operaciones de la raíz en piezas de debajo (P), núcleo (M) y piezas de encima (S) y prueba los cortes por orden de piezas totales (hasta 4 por lado). Una pieza es un relleno, un trazo o un texto de color liso, sin máscara. El núcleo lo reconoce una ruta rápida cualquiera sobre ese tramo (densidad, ovillo, recortes estrechos, tramas, oráculo, malla). P se dibuja antes y el núcleo se compone sobre P; S se dibuja después.

- P y S que son rectángulos lisos, opacos y sin recorte se pintan directamente por cobertura de área; un primer relleno de la página entera no se dibuja, solo da el color del papel.
- El resto de P y S va por el camino general (`band::render_bands` con base), solo sobre la caja de píxeles que tocan.
- Un recorte rectangular común del núcleo se quita, el núcleo se dibuja entero y se compone a través de él.
- Una cadena de más de 32 recortes, toda de rectángulos alineados, se copia a las piezas como un solo rectángulo (su intersección).
- El caso puro no cambia: las capas solo corren tras fallar todos los reconocedores de escena entera.

## Papel por ruta

| Ruta | Papel | Cómo |
| --- | --- | --- |
| densidad, ovillo, oráculo | lineal | papel por píxel dentro del modelo, una sola pasada |
| recortes estrechos | lineal | papel por banda; banda lisa = su color; si no, blanco y negro y `out = bajo·(B−N)/255 + N` |
| tramas | lineal | dos pasadas: color real (W) y tinta negra (T, fracción libre); `out = W − T + bajo·T/255` |
| malla | **no lineal** (lee el fondo) | un fondo blanco+un color se dibuja con y sin fondo y se mezcla con el peso; con más de un color, camino general |

## Lo que no llega

| Variante | Meta | Aquí (instrucciones) |
| --- | --- | --- |
| `out186fondo` guiones | ≤ 1,25 | 4,3× en ms; 0,11 G → 0,24 G |
| `out186duro` guiones | ≤ 2,3 | 2,4× en ms; 0,11 G → 0,19 G |

En guiones el núcleo son tramas (`hatch`) y componer sobre un papel que no es blanco cuesta dos dibujos del núcleo (W y T). La página tarda 1,6 ms, así que el coste fijo de dos pasadas y de reservar las imágenes pesa más que el dibujo. Lo que haría después: dar al modelo de la trama un papel uniforme (`compose_pixel` y `fast_fallback.rs` usan el blanco como 1,0 en los términos base) para dibujar una sola vez; es interior de Fidelidad 1 y no lo he tocado, y además no puede costar nada en el caso puro (habría que hacerlo con parámetro de constante genérica).

La malla con una pieza parcial debajo (`out186duro`) cuesta 1,5× en ms y 13,2 → 22,5 G: dos dibujos de la malla (con y sin fondo), mezclados con el peso.
