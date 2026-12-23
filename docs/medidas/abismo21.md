# Abismo 21: el plano girado vuelve al camino en flujo

La arena metió el plano entero del abismo dentro de `q a b c d e f cm`
(girado entre 8° y 22°). La página salía del flujo: 48 s y 3,8 GB.

## Qué la sacaba

- La rejilla rápida de rectángulos exigía la matriz alineada con los ejes; las
  manzanas de los niveles 6 a 10 pasan de los puntos que admite el trazador
  general, así que la página iba entera al camino general.
- Ya en flujo, los rótulos con matriz girada se rasterizaban glifo a glifo.
- El intérprete directo suponía la identidad al empezar cada bloque: dentro de
  `q … cm` casi todos se repetían en serie.

## Qué cambia

- Con cualquier matriz invertible (giro, sesgo, reflejo), la rejilla se lee en
  coordenadas de usuario y cada trazo se pinta como dos polígonos con el área
  exacta en cada subcelda. La letra diminuta, igual.
- Los trazos de menos de 1/4 de subcelda suman largo por ancho a lo largo del
  eje; las figuras de menos de una subcelda, su área en el centro.
- La matriz que se supone al empezar un bloque es la del último aceptado.
- Con la matriz alineada, el camino es el de antes.

Solo el camino de subpíxeles (flujo y escena simple) sabe de rejillas giradas;
el de bandas sigue con el trazador general.

La letra diminuta con matriz no alineada incluye la girada 90°: en páginas
densas, ese texto se rasterizaba glifo a glifo y ahora pasa por áreas, como el
horizontal. El dibujo de esas páginas cambia.

## Revisión

- Un trazo finísimo con coordenadas de 1e17 no acababa: ahora se recorta a la
  banda antes de recorrerlo y el recorrido tiene tope.
- Una figura larga e inclinada abría en cada banda la ventana de todo su ancho.
  2 000 tiras disjuntas a 45° con trazo de 0,3 px: 160,8 G antes, 6,3 G
  después; el camino general gasta 17,8 G. Mismo dibujo (máximo 1).
- El radio de las esquinas redondas y biseladas sale del mayor estiramiento de
  la matriz, no de la raíz del determinante.

## Cifras (`outg7`, 992 px, binario con LTO)

| | Base | Rama | Abismo sin girar (`outn5`) |
|---|---|---|---|
| Tiempo (máquina con carga 30 a 60) | 181 s | 1,0 a 2,1 s | 0,7 a 1,2 s |
| Instrucciones, 10 hilos | 3 918 G | 36,9 G | 32,0 G |
| Instrucciones, 1 hilo | | 33,6 G | |
| CPU | 276 s | 2,8 a 3,0 s | 2,3 a 2,4 s |
| Memoria | 1,5 a 3,8 GB | 190 MB | 190 MB |

Sin carga no se ha podido medir: el tiempo real es solo orientativo.

## Fidelidad

- Testigos en verde con las semillas de `outg7`, `outg8`, 4242 y 98765.
- Mismos bytes con 1, 2, 3 y 10 hilos.
- Los atajos de área, contra la cobertura exacta de los mismos polígonos:
  media 0,06, máximo 2.
- Páginas densas de prueba (giros de 0,3°, 17°, 45°, 90° con reflejo y un
  sesgo) contra `--exact --samples 64`: media 0,64 a 1,13 (la de 45° pasa de
  la tolerancia de 1). Con 16 muestras la referencia no sirve: difiere ella
  sola de la de 64 en 1,8 a 3,1.

### De dónde sale la diferencia con el exacto

Por piezas, sin girar, contando solo los píxeles con tinta, contra 64
muestras:

| Pieza | Media | p99 |
|---|---|---|
| Rectángulos trazados de 1 px o más | 0,8 a 1,4 | 3 a 6 |
| Trazos finísimos en celdas de 1 px | 2,2 | 9 |
| Rectángulos menores que el píxel | 4,4 | 16 |
| Letra de 2 a 0,05 px por em | 3,2 a 6,4 | 12 a 23 |

Manda la rejilla de 4 × 4 subceldas cuando las figuras son menores que el
píxel, y la letra diminuta por áreas. El solape de figuras no pesa: rejillas
con trazos que se pisan, 0,13 de media en toda la página (0,07 sin pisarse).

## Lo que el girado gasta de más que el recto

Instrucciones a un hilo con LTO, quitando cada pintado en un binario de usar y
tirar (`outg7` frente a `outn5`, sobre `dd8b087`):

| Pintado | Recto | Girado | Diferencia |
|---|---|---|---|
| Anillos de las manzanas | 2,3 G | 5,6 G | +3,3 G |
| Rótulos y demás letra | 3,8 G | 5,6 G | +1,8 G |
| Rellenos | 2,6 G | 2,4 G | -0,2 G |

La diferencia total del binario es de 4,5 G: inflar e interpretar cuestan lo
mismo. El sitio donde ganar es la cobertura de polígonos de anillos y rótulos.

## Límites

- Una rejilla girada con lados curvos o guiones sigue por el trazador general,
  con su tope de 16 384 puntos; por encima, camino general.
- Con menos de 32 MB comprimidos no se prueba el flujo (como antes).
