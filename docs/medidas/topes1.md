# Topes de memoria 1: reservas que decide el fichero (22-12-2026)

Base `fcff923`. La causa, en una frase: los topes eran por objeto y nada sumaba
lo que la página ya tenía vivo; además varios caminos montaban el doble o el
triple de lo que dibujan.

## Inventario

«Antes» es el tope de la base; «ahora», el de esta rama. Lectura del código:
las filas sin medida abajo no están medidas.

| Reserva | La decide | Tope antes | Tope ahora | Ámbito | Cuántas viven a la vez |
| --- | --- | --- | --- | --- | --- |
| Imagen gris, RGB, CMYK, índice o tinta, a RGB | `/Width`, `/Height` | 2^28 px; gris y RGB simples 1,5 GiB | igual por imagen, y 128 MiB por página antes de reducir | por objeto | todas las de la página |
| Imagen Flate RGB sin predictor (al dibujar) | `/Width`, `/Height` | 512 MiB cada una; exacto 1 GiB | 512 MiB la primera, 256 MiB entre todas | por objeto | todas |
| `/SMask` | tamaño de la máscara | 2^28 px, montada como RGB y alfa (4 bytes/px) | 1 byte/px, dentro del presupuesto | por objeto, compartida | todas |
| `/Mask` de 1 bit y por color | tamaño | 2^28 px, 1 byte/px | dentro del presupuesto | por objeto, compartida | todas |
| Plantilla `ImageMask` a trazado | tamaño y contenido | 2^28 px y 2^21 rectángulos cada una | 2^21 rectángulos por página; las siguientes, a media resolución | por uso (`Do`) | todas |
| JPEG secuencial: planos | cabecera SOF | 2^28 px; una fila de MCU | igual | por decodificación | una por hilo que lee |
| JPEG progresivo: coeficientes | cabecera SOF | 2^22 bloques (512 MiB) | 3·2^18 bloques a la vez (96 MiB) y 8 B por bloque de máscara | por decodificación | una |
| CCITT | `/Columns`, `/Rows`, datos | 2^20 columnas; salida hasta lo que pide la imagen | igual | por flujo | una |
| Predictores | `/Columns`, `/Colors`, `/BitsPerComponent` | fila de 64 MiB | igual; la imagen que se reduce los deshace fila a fila | por flujo | uno |
| Flujo descomprimido genérico | datos | 1 GiB | igual | por flujo | hasta una por hilo |
| Contenido de página, formularios y patrones | datos | 1 GiB entre los que se ejecutan | igual | por página | pila de formularios |
| Tabla de `Indexed` | `hival` | 1 GiB | `(hival+1)*n` bytes | por espacio | todas |
| Función de tipo 0 | `/Size`, `/BitsPerSample` | 1 GiB | lo que pide `/Size`, y 256 MiB | por función | todas |
| Función de tipo 4 | datos | 1 GiB | 64 MiB | por función | todas |
| Programa de fuente | datos | 1 GiB (64 MiB se comprobaba después) | 64 MiB al descomprimir | por fuente | una al leer |
| Precarga de patrones | datos | 16 MiB cada uno, 256 MiB en total | 16 y 128 MiB | por página | una tanda |
| Malla de retícula (tipo 5) y libre | datos | retícula sin tope de vértices; libre 2^20 triángulos | sin cambios | por sombreado | todos (y en paralelo al leer) |
| Teselado de parches | parches | 2^20 triángulos | igual | por sombreado | todos |
| Grupos de transparencia (capas) | anidamiento | 300 niveles por hilo, 10 hilos | 256 MiB entre todos los hilos (menos hilos) | por página | niveles × hilos |
| Tablas de `/TR` | número de máscaras | 32 MiB | igual | por página | todas |
| Celdas de mosaico | `/XStep`, `/BBox` | 100 000 celdas; una capa por celda | igual | por relleno | una por hilo |
| Flujos de objetos (caché) | datos | 256 MiB | igual | por documento | una caché |
| Pools de inflado en paralelo | datos grandes | 300 + 16 MiB y 128 MiB en vuelo | igual (se sueltan antes de varias imágenes grandes) | por proceso | uno |
| Glifos (caché), CMap, ToUnicode | fuentes | 2^23 puntos, 2^16, 2^18 | igual | por documento | una |

No revisadas aquí (otros agentes): `src/flate/`, `src/render/fast/{mesh,nest,memo}/`
y `coverage_cache.rs`.

## Cómo se reduce

`src/content/image_budget.rs`. Mientras las imágenes de la página caben en
128 MiB no cambia ni un byte. La que no cabe se promedia por áreas fila a fila,
a dos tercios de lo que queda hasta 192 MiB (como mucho 2^26 px; como poco 2^20,
y 2^14 cuando la página ya lleva 256 MiB). Solo se leen por filas el JPEG, los
Flate con o sin predictor; CCITT, LZW y las cadenas se decodifican enteros
(empaquetados) y se reducen al convertir. La cuenta solo crece: no hay
devoluciones que puedan repetirse.

Consecuencias: una imagen así reducida pierde detalle si se amplía mucho más
de 1000 px, y el modo exacto ve la imagen reducida (salvo las Flate RGB que se
decodifican al dibujar).

## Picos

Huella máxima (`peak memory footprint` de `/usr/bin/time -l`), a 1000 px, en
un M5 con carga entre 40 y 130: los tiempos no valen y no se dan. PDF
generados fuera del repositorio; todos de menos de 7,4 MB.

| Caso | Qué lleva | Antes (MB) | Ahora (MB) |
| --- | --- | ---: | ---: |
| gris1 | un gris de 22 000² | 3245 | 266 |
| gris_muchas | 16 grises de 8000² | 4106 | 287 |
| rgb_muchas | 16 RGB Flate de 8000² | 3797 | 280 |
| cmyk_muchas | 8 CMYK de 6000² | 1696 | 353 |
| smask1 | una `/SMask` de 16 384² | 1803 | 138 |
| smask_muchas | 16 `/SMask` de 10 000² | 2111 | 260 |
| mask_muchas | 16 `/Mask` de 16 384² | 4881 | 273 |
| plantillas | 16 `ImageMask` de 16 384² | 526 | 76 |
| plantilla_rects | un tablero de 2000² pintado 8 veces | 2220 | 284 |
| jpeg_prog1 | un progresivo gris de 16 384² | 2059 | 369 |
| jpeg_prog_muchos | 12 progresivos de 8000² | 2514 | 372 |
| jpeg_base_muchos | 8 secuenciales de 10 000², color | 2586 | 271 |
| grupos_hondos | 290 grupos anidados | 743 | 158 |
| indexed_bomba | tabla `Indexed` de 900 MiB | 911 | 10 |
| funcion0_bomba | tabla de tipo 0 de 900 MiB | 914 | 14 |
| funcion4_bomba | programa de tipo 4 de 900 MiB | 1814 | 74 (error) |
| fuente_bomba | programa de fuente de 900 MiB | 910 (error) | 74 (error) |
| patrones | 40 celdas de 15 MiB | 740 (error) | 508 (error) |
| forma_bomba | formulario de 900 MiB | 910 | 910 |
| malla_bomba | 4 retículas de 900 MiB | 26 765 | 24 740 |

## Lo que no baja de 400 MB

- **Contenido de página y de formularios** (`forma_bomba`; la bomba de página
  de 1 GiB no acaba en 280 s, ni antes en 60). Hay contenido legítimo medido
  de unos 550 MB: un tope menor lo rechazaría. Bajarlo pide ejecutar todo en
  flujo, no un tope.
- **Mallas de retícula**: el estándar no acota los vértices y se guardan todos
  (7 bytes cada uno, más la lectura en paralelo de los sombreados pequeños).
  Un corte que pare la bomba puede parar una malla legítima; queda por decidir.
- **Patrones** (508 MB): la precarga retiene la mitad que antes, pero no se ha
  averiguado qué ocupa el resto.
- Sin probar: `ObjStm`, xref, ToUnicode, CMap y mallas libres como bombas.

## Ficheros válidos grandes

Diferencia con lo que dibujaba la base, por píxel, sobre rayas de 3 px,
tableros y rampas (el listón del modo rápido es media 1 y p99 8):

| Caso | Media | p99 | Máxima | Antes / ahora (MB) |
| --- | ---: | ---: | ---: | --- |
| gris 20 000² (Flate, con y sin predictor) | 0,34 | 7 | 16 | 2682 / 266 |
| `/SMask` 15 000² | 0,25 | 5 | 13 | 1512 / 137 |
| `/Mask` 16 000² | 0 | 0 | 0 | 529 / 170 |
| progresivo gris 100 Mpx | 0,24 | 7 | 15 | 773 / 368 |
| progresivo color 4:2:0 100 Mpx | 0,49 | 8 | 16 | 869 / 386 |

Una `ImageMask` de 30 000² daba `Unsupported` y lo sigue dando.

## Sin cambios en lo de siempre

104 dibujos de las sesiones de `outn5` y `outn6` (700, 992, 1000 y 1008 px)
idénticos a la base, y el gigapíxel a 992. Con LTO y a 992 px, instrucciones
entre 0,997 y 1,007 de las de la base y mismo pico (`enigma` oscila un 20 %
entre repeticiones en los dos binarios). Conformidad 56/56, estabilidad 29/29,
fuzzing 150/150.
