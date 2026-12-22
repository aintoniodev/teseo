# Dos trozos intercalados por hilo: no pasa la puerta

> **Sin cambios de código.** Prototipo en `761acd0` (revertido en `14ea618`).

Idea de Galgo (MIT): cada hilo toma dos zonas seguidas en `u16` e intercala sus símbolos
mientras las dos están dentro de un bloque Huffman; cuando una acaba, la otra sigue sola.
La puerta era bajar al menos un 15 % los ciclos de decodificar en dos de tres sesiones.

Banco con LTO, M5 con carga de 30 (mínimo de 3 turnos alternos, descontada la preparación),
48 trozos reales de los primeros 64 MiB de cada flujo, 4 vueltas. Salida igual en los dos modos.

| Sesión | ciclos/valor, uno tras otro | intercalados | razón | instr./valor | IPC |
|---|---|---|---|---|---|
| gigapixel | 3,10 | 3,17 | 1,02 | 14,3 → 15,5 | 4,60 → 4,87 |
| helipuerto | 1,50 | 1,64 | 1,09 | 8,1 → 9,3 | 5,39 → 5,65 |
| abismo | 1,74 | 1,98 | 1,14 | 7,1 → 7,7 | 4,07 → 3,90 |

Con las instrucciones del modo de siempre y el IPC del intercalado saldría −6 %, −5 % y +4 %:
tampoco pasaría con un bucle mejor escrito, salvo que ese bucle cambiara el IPC. Ojo al
escribirlo: si el estado de un carril se pasa por `&mut` a una función no insertada, acaba en
memoria y los ciclos suben entre un 12 y un 23 %.

## Resolver y reducir en la misma pasada

Resolver y Adler ya van juntos en tramos de 16 KiB. Entregar a la reducción trozos de 64 o
16 KiB en vez de 512 KiB (`DELIVERY_SLICE`), con LTO: gigapixel 124,5 → 127,0 y 128,7 G
instrucciones, ciclos iguales o peores; helipuerto igual o peor. Descartado.

## No medido

Núcleos de eficiencia y de rendimiento por separado, el M1 Pro y parejas de literales
intercaladas (en el gigapixel casi no hay literales seguidos, ver `flate8.md`).
