# Gigapíxel en la GPU 1: ¿se puede inflar Flate en Metal?

Medido en un Apple M5 (10 núcleos: 4 de rendimiento y 6 de eficiencia, 16 GB), con la máquina compartida (carga de 5 a 30 durante las medidas, mínimos de varias vueltas). Resultado: **no gana**. Inflar en la GPU rinde hoy un tercio de lo que rinde la CPU entera y no hay camino a las metas de 0,6 s y 164 ms. El código de la sonda (`examples/gpu_inflate_probe.rs` y el envoltorio genérico de Metal `sys::metal::Compute`) no se fusionó: está en la rama `feat/gigagpu-1`, commit 19fa2d3.

## 1. Techo físico de la página

- Flujo: 2.537 MiB comprimidos, 6.442 MB de salida (RGB de 46341²), 2,5 de salida por cada byte comprimido.
- Leer el archivo, con la caché de páginas caliente: `dd` 2,66 GB en 0,148 s (18 GB/s, con copia). En frío desde el disco no lo he medido (`purge` pide permisos).
- Inflado en CPU, `inflate_roofline imagen`: 1 hilo, primeros 128 MiB, 1,82 GB/s; archivo entero con 10 hilos, 0,99 s de pared, 6,5 GB/s de salida y 7,5 s de CPU, es decir 0,86 GB/s por segundo de CPU. Las 7,5 s de CPU no se reparten igual entre los 4 núcleos P y los 6 E.
- Ancho de banda de memoria: no medido. Escribir y leer 6,44 GB son unos 13 GB de tráfico; con los ~150 GB/s de la ficha técnica serían unos 90 ms, así que la memoria no es el límite hoy.
- **Mínimo de esta página:** lo que manda es el cálculo de Huffman y de copias. 164 ms piden 39 GB/s de salida, seis veces lo que da la CPU entera. 0,6 s piden 10,7 GB/s, un 65 % más que hoy.

## 2. Estado del arte (de memoria, sin red; las cifras exactas no las he podido comprobar)

- nvCOMP (Deflate, GDeflate): rinde bien porque el compresor parte los datos en trozos independientes de 64 KiB o menos y cada trozo es un bloque de hilos. Nuestro flujo es uno solo, con bloques que se refieren a los 32 KiB anteriores.
- Gompresso (Sitaridi et al., ICPP 2016): también necesita bloques independientes; su aportación es resolver las referencias hacia atrás entre los hilos de un mismo bloque por rondas. No sirve para un flujo ya comprimido sin esa partición.
- Weißenberger y Schmidt (Huffman en GPU, ICPP 2018): decodifican un único flujo Huffman partiéndolo en subsecuencias que se autosincronizan; sirve para Huffman sin LZ77. En Deflate el alfabeto de longitudes y el de distancias se alternan y las copias dependen de la ventana, así que no es directo.
- Lo más parecido a un flujo único es el inflado especulativo con marcas (pugz, Kerbiriou y Chikhi 2019), que es el que ya usa Teseo en la CPU.

## 3. Prototipo

`gpu_inflate_probe PDF MB gpu BLOQUES_POR_HILO GRUPO BITS_LIT BITS_DIST`:

1. Decodifica en serie, con un decodificador propio, los primeros `MB` MiB y guarda dónde empieza cada bloque. Aquí hay un bloque dinámico cada ~32 KB comprimidos (~74 KB de salida): 80.000 bloques en todo el flujo, en vez de las pocas fronteras que halla el inflado especulativo.
2. En la GPU, un hilo por bloque: lee la cabecera, construye las tablas (primaria de 11 bits para literales y de 10 para distancias, el resto con decodificación canónica), decodifica sin conocer la ventana y deja la salida en `u16`, con marcas `0x8000 | índice` para los bytes de antes del bloque.
3. Compara con la referencia, resolviendo las marcas con la ventana real.

Exactitud: bytes distintos = 0 sobre 79 MB, 159 MB y 653 MB de salida (256 MiB comprimidos, 8.326 bloques).

**El 93,5 % de la salida son marcas** y la última de cada bloque está al final del bloque: en esta imagen todo depende de los 32 KiB anteriores, así que hay que guardar `u16` siempre y resolver después. No hay tramo de bytes puros al que cambiar.

Rendimiento del kernel (mejor de 4 vueltas, tiempo de GPU de Metal, sin CPU):

| hilos | con salida `u16` | sin escribir la salida |
| --- | --- | --- |
| 1.058 | 0,88 GB/s | |
| 4.185 | 1,92 GB/s | 4,8 GB/s |
| 8.326 | 2,03 GB/s | 4,8 GB/s |

- Sube con los hilos hasta unos 4.000 y se satura: **unos 2 GB/s de salida (0,8 GB/s comprimidos)**, un tercio de los 6,5 GB/s de la CPU.
- Sin escribir ni leer la salida sube a 4,8 GB/s: más de la mitad del tiempo se va en el tráfico de `u16` de cada hilo, no en Huffman. Ese 4,8 es un techo del decodificador solo, no de la página: la salida hay que guardarla.
- El tamaño de las tablas primarias no cambia nada (de 10/9 a 12/12 bits, 0,88 a 0,91 GB/s; a 15/15 baja a 0,64): no es la decodificación larga.
- GPU y CPU a la vez apenas se estorban: con la CPU inflando a tope el kernel pasó de 90,0 a 91 ms por vuelta y el inflado de la CPU de 994 a 1.013 ms (+2 %). O sea, las velocidades se suman: 6,5 + 2,0 = 8,5 GB/s, 0,76 s para inflar, antes de nada más.
- Abrir la GPU y compilar el kernel: 14,5 ms con la caché de Metal caliente (el ADR 0012 da ~80 ms en frío).

## 4. Lo que falta aunque el kernel fuera el doble de rápido

Cada uno suma tiempo o memoria al 0,76 s de arriba, y ninguno lo he construido:

- Cadena de ventanas entre trozos: como casi todo son marcas, hay que resolver en orden los 32 KiB del final de cada bloque (80.000 pasos), y la salida `u16` de un envío tiene que esperar a la anterior.
- Memoria: 6,44 GB de salida en `u16` son 12,9 GB. Con el tope de +50 MB sobre `main` solo caben envíos de unos pocos MB, lejos de los 8.000 hilos con 74 KB cada uno (más de 1 GB). Con envíos así de pequeños la GPU no se llena. Las tablas por hilo (unos 7 KB) ya suman 60 MB con 8.000 hilos.
- Reducción en la misma GPU: no escrita. Su tráfico sería otra pasada de `u16` (lectura) más el sumado por filas con posiciones que solo se conocen cuando se conoce el tamaño de todos los bloques anteriores.
- Los ~80 ms de compilar en frío cuentan entera en la medida de la arena.

## 5. Conclusión

- Meta 1 (≤ 0,6 s en frío): hace falta 10,7 GB/s de salida; la CPU da 6,5 y la GPU, hoy, 2,0. Aun con un kernel 2× mejor (4 GB/s) saldrían ~0,65 s de inflado sin contar nada de lo del apartado 4. No se alcanza.
- Meta 2 (≤ 164 ms): imposible, 39 GB/s de salida.
- La página queda como en `main`, con la CPU.

Qué haría después, si se quisiera insistir: (a) un hilo por bloque con las tablas de cada bloque en memoria de grupo compartida entre 32 hilos que decodifican subsecuencias del mismo bloque con autosincronización (Weißenberger), para sacar las tablas del tráfico; (b) reducir sin materializar la salida: un primer envío que solo cuente el tamaño de cada bloque y otro que decodifique y sume; (c) comprobar antes en un M5 Pro o Max, que tiene 2-4 veces más núcleos de GPU, porque aquí el límite es el ancho de la GPU.
