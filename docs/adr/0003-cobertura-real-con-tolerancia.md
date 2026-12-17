# Cobertura real, con tolerancia medida

Teseo pinta cada píxel según la parte que cubre la figura. La norma también permite pintar entero todo píxel tocado, que es mucho más rápido en `ovillo` y `guiones`, pero así se pierde el dibujo que esconden.

Se admite aproximar detalles menores que un píxel si la diferencia con la referencia, sobre 255, no pasa de 1 de media ni de 8 en el percentil 99. El modo exacto se construye antes que ninguna aceleración, porque cinco monstruos no tienen referencia en la arena.
