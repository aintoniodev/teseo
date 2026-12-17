# Encargo

Construye Teseo, un lector de PDF en Rust, sin dependencias, para pdf-arena. Las palabras de la competición están en [GLOSSARY.md](../GLOSSARY.md), y los tipos y módulos, en [arquitectura.md](arquitectura.md).

## Meta

Las doce pruebas salen correctas y diez veces más rápidas que el mejor rival correcto, medido en el mismo Mac. El orden de prioridad es corrección, tiempo, memoria (2 GB como máximo) y CPU.

Si una prueba no llega a 10×, se cambia de algoritmo. Ni se pule el que hay ni se baja la meta (ADR 0006).

## Principio

El coste sigue a lo que se ve, no a lo que hay en el archivo (*output sensitivity*). Comprobación: con más complejidad y la misma imagen, el tiempo no sube en proporción.

## La base

| Término | Qué hace | Comprobación |
| --- | --- | --- |
| Modo exacto | Dibuja sin aceleraciones y produce las referencias | Media ≤ 1 y p99 ≤ 8 frente a las referencias de la arena |
| *Sparse strips* | Guarda solo el borde de cada figura, en tiras de 4 píxeles de alto | La memoria crece con el borde, no con el área |
| *Metamorphic testing* | Reescribe el PDF sin cambiar su significado | 20 semillas dan la misma imagen. Otras 5 quedan reservadas para antes de fusionar |
| *Roofline model* | Calcula el tiempo mínimo posible según los bytes que se mueven | Cada PR de velocidad trae el mínimo, el tiempo medido y la distancia |

## Los monstruos

| Monstruo | Algoritmo | Comprobación |
| --- | --- | --- |
| `fractal` | *Hash-consing* con memoización. La posición se redondea a 1/16 de píxel si cumple la tolerancia | Un nivel más de anidamiento añade menos de un 20 % de tiempo |
| `babel` | *Hash-consing*, *prefiltering* analítico bajo el píxel y *floating origin* en el zoom | Error de *prefiltering* ≤ 1 sobre 255. Dentro de la tolerancia con la referencia de la arena |
| `gigapixel` | *Speculative two-stage decoding* de Flate | Bytes idénticos al modo en serie y al menos 5× con 10 núcleos |
| `oraculo` | *Loop rolling*, tras reducir cada paso a una forma única, y *cycle detection* con igualdad bit a bit | Detecta el bucle en todas las semillas. Resultado idéntico al de ejecutar todos los pasos |
| `guiones` | *Prefiltering* analítico | Error ≤ 1 sobre 255 por píxel |
| `malla` | *Micropolygon rasterization* por filas con NEON, y Flate en paralelo | Como máximo 0,52 s |
| `abismo` | *Structural index* con NEON, y Flate en paralelo porque el texto ocupa 404 MB | Al menos 1 GB/s por núcleo y el mismo resultado que el lector sencillo |
| `infinito` | *Structural index*, *hash-consing* y *list ranking* si gana al recorrido en serie | La página 999.999 hereda bien el tamaño y el giro |
| `ovillo` | *Structural index* y *sparse strips*, con cobertura exacta donde se cruzan muchas agujas | Dentro de la tolerancia con la referencia de la arena |

## Prohibido

Está prohibido cualquier atajo que dependa de cómo está escrito el archivo (ADR 0002).

## Antes de empezar una tarea

Explica con tus palabras los términos que te tocan y cómo vas a comprobar cada uno.

## Fuentes de los términos

- *Hash-consing* con memoización: [Hashlife](https://en.wikipedia.org/wiki/Hashlife), Gosper, 1984.
- *Speculative two-stage decoding*: [rapidgzip](https://arxiv.org/pdf/2308.08955), Knespel y Brunst, 2023.
- *Loop rolling*: [RoLAG](https://dse.in.tum.de/wp-content/uploads/2025/02/Loop-Rolling-CGO-2022.pdf), CGO 2022.
- *Cycle detection*: [algoritmo de Brent](https://en.wikipedia.org/wiki/Cycle_detection).
- *Prefiltering*: [Filtering by repeated integration](https://www.cs.princeton.edu/courses/archive/spr04/cos426/papers/heckbert86.pdf), Heckbert, 1986.
- *Sparse strips*: [Vello](https://github.com/linebender/vello), Linebender.
- *Structural index*: [simdjson](https://arxiv.org/abs/1902.08318), Langdale y Lemire, 2019.
- *Micropolygon rasterization*: [Data-Parallel Rasterization of Micropolygons](https://diglib.eg.org/handle/10.2312/EGGH.HPG09.059-068), Fatahalian y otros, 2009.
- *List ranking*: [algoritmo de Helman y JáJá](https://dev.to/downey/the-helman-and-jaja-list-ranking-algorithm-4486).
- *Metamorphic testing*: [GLFuzz](https://www.doc.ic.ac.uk/~afd/papers/2017/OOPSLA.pdf), Donaldson y otros, 2017.
- *Floating origin*: [Using a Floating Origin](https://www.wikiwand.com/en/articles/Floating_origin), Thorne, 2005.
- *Roofline model*: [informe de Berkeley](https://www2.eecs.berkeley.edu/Pubs/TechRpts/2008/EECS-2008-134.pdf), Williams, Waterman y Patterson.
