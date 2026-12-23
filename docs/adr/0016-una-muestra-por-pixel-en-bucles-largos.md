# Una muestra por píxel en los sombreados con bucles largos

Un sombreado de tipo 1 cuya función Type 4 repite 64 vueltas o más de un paso con una comparación se evalúa una vez por píxel en el modo rápido, sea cual sea la fórmula. Antes solo lo hacía el Mandelbrot de `fractal` y el resto se sondeaba para decidir si promediaba varias muestras.

Cada muestra cuesta cientos o miles de vueltas, y el borde de estos dibujos tiene detalle a cualquier escala: promediar más muestras multiplica el tiempo sin llegar a un dibujo exacto. En `oraculo` y `firmamento` la diferencia media con la respuesta calculada es de 0,4 o menos y el p99 es 0.

**Lo que se pierde:** una trama más fina que el píxel calculada con un bucle así sale con dientes en vez de promediada. No conocemos ningún PDF real que lo haga. El modo exacto no cambia.

## También las funciones de celdas enteras

Un programa Type 4 cuyo color solo depende de las coordenadas truncadas tiene un color por celda entera. Entran las rondas reconocidas y los programas rectos y de enteros de 2.000 instrucciones o más que empiezan truncando las dos entradas. Mientras un píxel mida como mucho celda y media, se toma el color de la celda de su centro, como en una imagen sin interpolar. Más pequeño, se promedia.

**Lo que se pierde:** con píxeles de entre una y celda y media, una trama de celdas como un damero fino da muaré en vez de gris.
