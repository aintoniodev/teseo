# Abismo 20: cuántos hilos de cada oficio

El abismo (404 MB de contenido) tiene que dibujarse en la arena (M1 Pro, 8
núcleos rápidos y 2 lentos) en 300 ms o menos. Con `fcff923` la arena mide
página 0,462 s, CPU 2,57 s y 2,77 s de esperas sumadas. **No se llega.**

## Método

El M5 de desarrollo tiene 4 núcleos rápidos y 6 lentos y estaba muy cargado:
la pared no distingue repartos. Se anotó la CPU de hilo de cada tarea (inflar
un trozo, resolverlo, cortar un bloque, interpretarlo, aceptarlo, prepararlo,
pintar cada banda, la cola), con el mínimo de 9 ejecuciones (7 con la segunda
semilla), y se simularon los repartos sobre 8 procesadores iguales, con las
mismas colas y ventanas que el programa. La instrumentación no se integra.
Los costes son de un binario sin LTO.

CPU por fase (ms), primera semilla: inflar 624, cortar 33, interpretar 466,
preparar 107, pintar 767; total 2011, o sea 251 ms entre 8.

## Resultado de la simulación (8 procesadores)

| Reparto | n5 | n6 |
|---|---|---|
| Actual (3 inflan, 4 interpretan, 4 de bandas) | 407 ms | 448 ms |
| 8 de bandas | 359 | 384 |
| 4 inflan | 380 | 416 |
| 8 de bandas y 4 inflan (se probó y se retiró) | 331 | 351 |
| Sin oficios, ventana de 8 bloques | 316 | 337 |

El actual ocupa el 62 % de los 8 procesadores. Quitar los oficios del todo da
3 o 4 puntos más que cambiar dos constantes, a cambio de rehacer la tubería:
no se hizo. Con ventana de 24 bloques la simulación baja a 294 ms, pero eso es
más memoria y no está medido.

## Lo medido en el programa

- Mismos bytes que la base con 1, 2, 3, 8 y 10 hilos, en las dos semillas, y
  las 19 páginas del corpus n5 iguales.
- Instrucciones iguales. Cambios de contexto +6 a +8 % y esperas +70 % (hay
  más hilos esperando). Memoria del abismo: de 1 a 5 MB más de mediana, con
  máximos de 199 a 203 MB (la base, 192 a 200).
- Despertar lento (`wakecmp.py`, 5 turnos): igual con 0 µs; con 2000 y 5000 µs
  mejor en mínimo y mediana.
- La ganancia de tiempo **no se ha visto** en esta máquina: solo la da la
  simulación.
- Medido después con LTO, 9 turnos alternos y carga alta: medianas de 959 a
  732 ms (n5) y de 668 a 677 (n6); con despertar de 300 µs, de 965 a 946 y de
  579 a 805. Sin ganancia clara, **se retiró** el reparto y quedan 4 de bandas
  y 3 de inflado. Falta repetirlo con la máquina en reposo.

## Lo que queda

Aun con 331 ms simulados sobre los costes de esta máquina, en el M1 Pro hace
falta además gastar menos CPU: inflar, interpretar y pintar.
