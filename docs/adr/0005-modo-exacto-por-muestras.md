# El modo exacto evalúa la página punto a punto

El modo exacto elige muchos puntos dentro de cada píxel y calcula el color final de la página en cada uno. En un punto, una figura está o no está, así que no hay bordes suavizados que mezclar. El color del píxel es la media de sus puntos.

Esto evita la *conflation*: si cada figura se mezcla con su propia cobertura, dos figuras que comparten borde dejan ver el fondo entre ellas. El modo exacto no tiene ese error, y las aceleraciones se miden contra él.

## Opciones descartadas

- Un rasterizador normal con más resolución. En `fractal` y `babel` habría que dibujar miles de millones de piezas. Al evaluar un punto solo se baja por las piezas que lo contienen.
- Tomar a MuPDF o a PDFKit como referencia. Sirven para contrastar donde aciertan, pero ninguno acierta en todo.

## Consecuencias

- Los puntos siguen una secuencia fija de baja discrepancia. Una rejilla regular falla mucho con bordes horizontales y verticales.
- La referencia tiene ruido. Se comprueba repitiéndola con otra secuencia, y la diferencia tiene que quedar muy por debajo de la tolerancia.
