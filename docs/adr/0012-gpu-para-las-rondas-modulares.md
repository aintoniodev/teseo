# La GPU ayuda con las rondas modulares

Las rondas reconocidas de `enigma`, `(x, y) → (y, (x + a·y² + c·y + k) mod m)` con coeficientes por ronda, son una permutación de pares: no hay nada que saltarse y solo queda hacerlas. En CPU ya cuestan cuatro instrucciones NEON por cuatro carriles, y un M5 entero tarda en torno a 1 s en las 10^11 carril-rondas. La GPU del mismo chip las hace en la cuarta parte, así que Teseo la usa además de la CPU, con la que se reparte las celdas.

Metal se carga con `dlopen` solo cuando hay rondas reconocidas: cero crates (ADR 0001), ningún enlace ni arranque añadido para el resto de documentos, y el `unsafe` queda en `sys` (ADR 0004). La aritmética es entera y exacta en las dos, así que la imagen es la misma byte a byte la calcule quien la calcule. Sin GPU, con `TESEO_GPU=0` o con `TESEO_THREADS=1`, todo va por la CPU.

## El arranque en frío

No hay compilador de Metal al construir ni se guarda nada entre ejecuciones, así que el kernel se compila en cada máquina nueva. Lo que se hace para que cueste poco:

- El dispositivo se pide con `MTLCopyAllDevices`: en una sonda sin carga tarda unos 5 ms, frente a 25 ms de `MTLCreateSystemDefaultDevice`.
- Hasta que la GPU está lista calculan dos hilos menos que núcleos hay. El compilador de Metal es otro proceso y, con todos los núcleos ocupados, la GPU tardaba unos 200 ms en estar lista en frío en vez de 80.
- Los envíos son de hasta 1024 bloques de CPU; con menos, la GPU no se llena.
- Si un envío falla, sus celdas se rehacen en la CPU repartidas entre los hilos.

## Opciones descartadas

- Solo CPU. No baja de 1 s aquí.
- Kernel más pequeño o sin `metal_stdlib`. El frío de compilar es casi todo coste fijo: un kernel trivial tarda lo mismo.
- Subir la prioridad del hilo que abre la GPU. Mejora poco y de forma irregular, porque quien compila es otro proceso.
- Componer rondas lineales seguidas en una transformación afín. Con cuadráticas y lineales al azar las tandas son de dos de media: el ahorro estimado (~18 %, sin medir) no paga dos formas de paso en cada núcleo.
- SME2 en modo streaming. En el M5, `mla` y `sqrdmulh` con registros Z rinden menos que en NEON.
- Carriles de 16 bits. La reducción pide más instrucciones y no compensa el doble de carriles (estimado, sin medir).

## Consecuencias

- La primera ejecución compila el kernel (en este M5, unos 80 ms hasta tener la GPU lista, frente a unos 12 ms con la caché de Metal ya llena); la CPU trabaja mientras tanto.
- El tiempo de estas páginas depende de lo ocupada que esté la GPU.
