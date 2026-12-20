# La GPU ayuda con las rondas modulares

Las rondas reconocidas de `enigma` son una permutación de pares: no hay nada que saltarse y solo queda hacerlas. En CPU ya cuestan cuatro instrucciones NEON por cuatro carriles, y un M5 entero tarda en torno a 1 s en las 10^11 carril-rondas. La GPU del mismo chip las hace en la cuarta parte, así que Teseo la usa además de la CPU, con la que se reparte las celdas.

Metal se carga con `dlopen` solo cuando hay rondas reconocidas: cero crates (ADR 0001), ningún enlace ni arranque añadido para el resto de documentos, y el `unsafe` queda en `sys` (ADR 0004). La aritmética es entera y exacta en las dos, así que la imagen es la misma byte a byte la calcule quien la calcule. Sin GPU, con `TESEO_GPU=0` o con `TESEO_THREADS=1`, todo va por la CPU.

## Opciones descartadas

- Solo CPU. No baja de 1 s aquí.
- SME2 en modo streaming. En el M5, `mla` y `sqrdmulh` con registros Z rinden menos que en NEON.
- Carriles de 16 bits. La reducción pide más instrucciones y no compensa el doble de carriles (estimado, sin medir).

## Consecuencias

- La primera ejecución de un binario compila el kernel (unos cientos de milisegundos); la CPU trabaja mientras tanto.
- El tiempo de estas páginas depende de lo ocupada que esté la GPU.
