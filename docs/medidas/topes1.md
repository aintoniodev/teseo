# Topes de memoria 1: reservas que decide el fichero (22-12-2026)

Inventario sobre `fcff923`; medidas contra `8aac330` (con la PR #119). La causa, en una frase: los topes eran por objeto y nada sumaba
lo que la página ya tenía vivo; además varios caminos montaban el doble o el
triple de lo que dibujan.

## Inventario

«Antes» es el tope de la base; «ahora», el de esta rama. Lectura del código:
las filas sin medida abajo no están medidas.

| Reserva | La decide | Tope antes | Tope ahora | Ámbito | Cuántas viven a la vez |
| --- | --- | --- | --- | --- | --- |
| Imagen gris, RGB, CMYK, índice o tinta, a RGB | `/Width`, `/Height` | 2^28 px; gris y RGB simples 1,5 GiB | al doble de lo que se dibuja cuando la página pasa de 128 MiB; 2^30 px de origen | por página | todas las de la página |
| Imagen Flate RGB sin predictor (al dibujar) | `/Width`, `/Height` | 512 MiB cada una; exacto 1 GiB | igual una sola; varias que pasan de 256 MiB, al doble de lo dibujado | por página | todas |
| `/SMask` | tamaño de la máscara | 2^28 px, montada como RGB y alfa (4 bytes/px) | 1 byte/px; compartida, se lee una vez al mayor tamaño de las que la usan | por máscara | todas |
| `/Mask` de 1 bit y por color | tamaño | 2^28 px, 1 byte/px | reducida como su imagen | por tamaño, compartida | todas |
| Plantilla `ImageMask` de color liso | tamaño y contenido | 2^28 px y 2^21 rectángulos cada una | 2^20 rectángulos por página, y 2^17 entre las densas; las demás, máscara de 8 bits como una imagen | por plantilla distinta | todas |
| Plantilla con patrón o degradado | tamaño y contenido | igual | un trazado por objeto, reutilizado; sin total de página entre objetos distintos ni en las incrustadas | por objeto | todas |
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
| Malla de retícula (tipo 5) | datos | sin tope de vértices | 2^25 por página; la que no cabe se diezma (hasta 2^21), con cualquier filtro; 2^16 por malla entran siempre | por página | todas |
| Malla libre y parches | datos | 2^20 triángulos | igual | por sombreado | todos |
| Teselado de parches | parches | 2^20 triángulos | igual | por sombreado | todos |
| Grupos de transparencia (capas) | anidamiento | 300 niveles por hilo, 10 hilos | 256 MiB entre todos los hilos (menos hilos) | por página | niveles × hilos |
| Tablas de `/TR` | número de máscaras | 32 MiB | igual | por página | todas |
| Celdas de mosaico | `/XStep`, `/BBox` | 100 000 celdas; una capa por celda | igual | por relleno | una por hilo |
| Flujos de objetos (caché) | datos | 256 MiB | igual | por documento | una caché |
| Pools de inflado en paralelo | datos grandes | 300 + 16 MiB y 128 MiB en vuelo | igual (se sueltan antes de varias imágenes grandes) | por proceso | uno |
| Glifos (caché), CMap, ToUnicode | fuentes | 2^23 puntos, 2^16, 2^18 | igual | por documento | una |

No revisadas aquí: `src/flate/`, `src/render/fast/{mesh,nest,memo}/` y
`coverage_cache.rs`.

## Cómo se reduce

`src/content/deferred.rs` e `image_budget.rs`. Las imágenes y las plantillas
de color liso quedan pendientes hasta que la escena está entera; entonces se sabe el mayor tamaño al que se
dibuja cada una, y el resultado no depende del orden ni de los hilos.

- Si caben en 128 MiB no cambia ni un byte.
- Si no, cada una se lee al doble, por eje, de lo que se dibuja, o más si
  sobra: se reparten hasta 192 MiB. No se baja del doble.
- Las que otra opaca tapa en el mismo sitio, y las que caen fuera de la vista,
  no cuentan y se guardan en un píxel.
- Una plantilla es densa si sus rectángulos son más que los píxeles que ocupa
  a esa escala. Las densas comparten 2^17 rectángulos; con las demás, 2^20 por
  página, en el orden de su número de objeto y contando una vez las repetidas.
  Las que no caben son la media de área de sus píxeles, pintada con el color de
  relleno. Se decide solo con la escala: ni el recorte ni el azulejo cuentan.
- Las plantillas que van a máscara se leen al doble de su mayor tamaño a la
  escala de la página, quepa o no: antes, bajo presupuesto, se leían enteras.
  Si aun así un píxel cubre demasiadas celdas (la misma plantilla a tamaños muy
  distintos), se integra un nivel ya promediado de la máscara.
- Una imagen de 1 bit en gris, sin máscara, de 2^22 píxeles o más se lee
  reducida aunque quepa si al doble de lo dibujado queda como mucho la mitad de
  sus píxeles (se dibuja a unos 0,35 por lado o menos), contando bits por
  palabra (`src/content/bits.rs`). La misma cuenta sirve para las máscaras de
  plantilla.
- Las imágenes que comparten máscara forman un tramo con sus pesos
  (`deferred/reading.rs`). Pasado el presupuesto se leen entre hilos las de
  1 Mpx o menos, y varios tramos a la vez mientras sus máscaras sumen 2^24
  píxeles o menos.
- Solo si el doble de lo dibujado pide más de 512 MiB se reduce por debajo:
  eso ya son decenas de capas a página completa.
- El color se promedia pesado por el alfa.
- El modo exacto lee siempre las imágenes enteras.

La escena es de la vista con que se construye (`build_scene_for`); el visor la
rehace por azulejo. Se pierde detalle solo por encima de 512 MiB.

## Picos

Huella máxima (`peak memory footprint` de `/usr/bin/time -l`), a 1000 px, en
un M5 cargado: los tiempos no valen y no se dan. La huella de un mismo binario
varía entre tandas (`plantillas`, de 136 a 526 MB). PDF generados fuera del
repositorio; todos de menos de 7,4 MB.

| Caso | Qué lleva | `8aac330` (MB) | Ahora (MB) |
| --- | --- | ---: | ---: |
| gris1 | un gris de 22 000² | 3245 | 203 |
| gris_muchas | 16 grises de 8000² | 4105 | 203 |
| rgb_muchas | 16 RGB Flate de 8000² | 3796 | 342 |
| rgb2 | dos RGB Flate | 670 | 623–718 |
| rgb4 | cuatro RGB Flate | 1225 | 428 |
| cmyk_muchas | 8 CMYK de 6000² | 1115 | 202 |
| smask1 | una `/SMask` de 16 384² | 1803 | 202 |
| smask_muchas | 16 `/SMask` de 10 000² | 2111 | 203 |
| mask_muchas | 16 `/Mask` de 16 384² | 4684 | 259–719 |
| plantillas | 16 `ImageMask` de 16 384² | 136–526 | 170–526 |
| plantilla_rects | un tablero de 2000² pintado 8 veces | 2119 | 45 |
| jpeg_prog1 | un progresivo gris de 16 384² | 2059 | 419 |
| jpeg_prog_muchos | 12 progresivos de 8000² | 2514 | 442 |
| jpeg_base_muchos | 8 secuenciales de 10 000², color | 2586 | 202 |
| grupos_hondos | 290 grupos anidados | 743 | 158 |
| indexed_bomba | tabla `Indexed` de 900 MiB | 910 | 10 |
| funcion0_bomba | tabla de tipo 0 de 900 MiB | 914 | 14 |
| funcion4_bomba | programa de tipo 4 de 900 MiB | 1816 | 74 (error) |
| fuente_bomba | programa de fuente de 900 MiB | 910 (error) | 74 (error) |
| patrones | 40 celdas de 15 MiB | 624–728 (error) | 674 (error) |
| forma_bomba | formulario de 900 MiB | 910 | 910 |
| malla_bomba | 4 retículas de 900 MiB | 26 765 (`fcff923`) | 405 |

`rgb2` oscila entre 556 y 718 MB (`8aac330`, entre 670 y 718), y
`mask_muchas` entre 259 y 719 con el mismo binario.

Casos de la rama de plantillas, contra `da1e78f` (10 hilos salvo que se diga;
máquina cargada, los tiempos son orientativos):

| Caso | `da1e78f` | Ahora |
| --- | --- | --- |
| periódico con 12 de 40 tiras de trama al azar | 1392 MB, 88 s | 112 MB, 0,7 s |
| dos tableros de 1 px, un hilo | unos 390 s | 2,4 s, 81 MB |
| tramado de 1 px dibujado dos y cuatro veces | 347 y 319 MB | 28 y 26 MB |
| un tablero de 2000² pintado 8 veces | 429 MB, 20 s | 45 MB, 1,3 s |
| imagen gris de 1 bit de 5900² | 247 MB, 22 800 M instr. | 22 MB, 5460 M |
| `v_smask` | 433 MB (`8aac330`, 386) | 293 MB |
| 1000 imágenes con una `/SMask` común de 4000² | 230 MB, 8–20 s | 234 MB, 1,5–2,2 s (`8aac330`, 610 MB y 1,2–1,6 s) |

La última, con un hilo, tarda unos 7 s: ejecuta 73 000 M de instrucciones
contra 12 300 M de `8aac330`, que no reduce. Frente a la misma página con la
máscara ya promediada, se desvía 0,7 de media (p99 7); `8aac330`, 8,8 (p99 35).

## Lo que pasa de 400 MB

- **`rgb2`, `jpeg_prog*`, `plantillas` y `mask_muchas`** (según la tanda)
  bajan respecto a la base pero no llegan a la meta.
- **Contenido de página y de formularios** (`forma_bomba`): hay contenido
  legítimo de unos 550 MB; queda para otra rama.
- **Patrones**: la precarga retiene memoria que no se ha averiguado.
- Imágenes enormes dibujadas aún más grandes (casi todo fuera de la página) no
  se pueden reducir sin perder detalle y no tienen tope común.
- Sin probar: `ObjStm`, xref, ToUnicode, CMap y mallas libres como bombas.

## Ficheros válidos grandes

Diferencia por píxel con `8aac330`, a 1000 px (listón: media 0,5 y p99 8):

| Caso | Media | p99 | Máxima |
| --- | ---: | ---: | ---: |
| 100 fotos Flate de 1000² apiladas | 0 | 0 | 0 |
| 100 fotos JPEG de 1,5 Mpx apiladas | 0 | 0 | 0 |
| tres grises de 100 Mpx, en los dos órdenes | 0,31 | 7 | 14 |
| una repetida a tres tamaños | 0,36 | 7 | 14 |
| clave de color magenta y `/SMask` con negro escondido | 0 | 0 | 0 |
| tramado de 1 px dibujado dos y cuatro veces, contra la base | 0,25–0,51 | 1 | 1 |
| periódico 1 bit a 1200 ppp en 40 tiras, semitono | 0 | 0 | 0 |
| anotación con `/SMask` y formulario con plantilla reutilizado | 0 | 0 | 0 |
| gris 20 000² (con y sin predictor) | 0,32 | 6 | 13 |
| `/SMask` 15 000² y `/Mask` 16 000² | 0 | 0 | 0 |
| progresivo gris 100 Mpx | 0,22 | 6 | 13 |
| progresivo color 4:2:0 100 Mpx | 0,47 | 6 | 13 |

Frente a la media de área exacta, el periódico denso da media 0,08, p99 1 y
máxima 1; los tableros, 0,49 y 0,5, como `8aac330`, del que se apartan 0,46 de
media (p99 1, máxima 14). Las tramas al azar que aún van a rectángulos salen
unos 21 niveles más claras que la media de área: pasa igual en `8aac330`.

## Sin cambios en lo de siempre

104 dibujos de las sesiones de `outn5` y `outn6` (700, 992, 1000 y 1008 px)
idénticos a `8aac330`. Con LTO y a 992 px, instrucciones entre 0,993 y 1,004
de las de la base, salvo `enigma`, que oscila entre 10 000 y 14 000 M con
cualquiera de los tres binarios. Conformidad 56/56, estabilidad 37/37, fuzzing 300/300. Los
PDF con plantillas dan los mismos bytes con 1, 3 y 10 hilos.

Tras traer `integra/gemelos` (`434108f`): 104 dibujos de arena iguales a los de
`teseo_int8`; de 816 PDF reales cambian 3 respecto a `434108f`
(`perf_codecs_ccitt`, `perf_codecs_jbig2`, `perf_images_scan_bilevel`), los
tres sin ningún bloque distinto de sus jueces.
