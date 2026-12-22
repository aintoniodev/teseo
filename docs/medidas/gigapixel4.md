# Gigapixel 4: bajar de 1,30 s el inflado en paralelo (sin ganancia)

> **Sin cambios de código.** El único candidato (`a1bafbe`, revertido en `e8354fd`) solo ganaba sin LTO.

Medido en un M5 (4+6 núcleos) con carga de 8 a 40. Base `fcff923`, corpus `outn5` (992 px).

## Sobrecoste del modo paralelo (con LTO)

| Sesión | 1 hilo | 10 hilos |
|---|---|---|
| gigapixel | 99,5 G · 24,9 Gc | 124,9 G · 31,2 Gc |
| helipuerto | 23,3 G · 4,7 Gc | 27,2 G · 5,5 Gc |
| abismo | 29,9 G · 6,6 Gc | 33,7 G · 8,4 Gc |
| malla | 12,1 G · 4,0 Gc | 12,5 G · 4,1 Gc |

(G = instrucciones, Gc = ciclos.) Casi toda la salida del gigapixel, del abismo y del helipuerto
se decodifica en `u16` (de 92 a 99 %); la malla ya va casi toda en bytes.

## Fases del gigapixel (sin LTO: valen las proporciones, no las cifras)

Decodificar con marcas, con tablas y búsqueda, ~105 G; resolver ~37 G; reducir 9,5 G
(1,5 por byte); Adler 5,7 G. En helipuerto resolver pesa tanto como decodificar; en abismo,
buscar comienzos de bloque es ~20 % del inflado.

## El reparto no deja hilos parados

Simulación de la tubería con 8 hilos iguales y el coste de CPU de cada trozo (mínimo de 3):
gigapixel 1,540 s frente a 1,527 s de ideal (7,93 de 8 ocupados), helipuerto 0,230 frente a
0,228. No modela cerrojos, despertares, ancho de memoria ni lo que la página hace fuera de la
tubería. En la arena la página usa 6,6 núcleos (9,80 s de
CPU en 1,491 s); la cifra de 5,5 que se manejó al principio incluía abrir el fichero.

## Probado y descartado

| Prueba | Resultado |
|---|---|
| Copias de solo longitud por la vía corta | Sin LTO −8 % instr. y −23 % ciclos; con LTO 124,4 → 126,9 G y 30,8 → 30,5 Gc. Revertido |
| Lo mismo en `decode_marker_fast` | Sin LTO, +9 % instr. en gigapixel |
| `COMBINED_BITS` 13 y 14 (sin LTO) | Más ciclos: 36 → 38 y 49 Gc |
| `resolve` por bloques de 8, 16, 32 y rachas consecutivas (banco suelto con datos reales) | Todas peores que el actual (3,0–3,5 instr. por valor frente a 4,1–5,8) |
| Trozos de 1 MiB a 256 KiB | Más instrucciones: hasta +17 % |
| Tope en vuelo de 256 y 512 MiB | Menos esperas, pero 550–840 MB de memoria |

## No hecho

Pasar a bytes cuando el antecesor ya acabó: según la simulación solo cubriría el 15 % de la
decodificación del gigapixel (22 % en helipuerto), unos pocos puntos de instrucciones a cambio
de tocar la cadena. La búsqueda de bloques ya filtra como la de Parrocha.
