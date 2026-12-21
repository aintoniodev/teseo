# Babel 10: pintura del relleno con el modelo de la arena

Objetivo no alcanzado en velocidad: `out186` página 1 ≤ 1,5 ms y página 2 ≤ 5 ms,
y la forma antigua (`out836`) sin empeorar. Corrección sí: dif 0.0000 en ambas
páginas (`out186` y `out836`), 13 sesiones restantes idénticas byte a byte.

Máquina cargada (carga 10–70): el tiempo de pared es poco fiable; las
instrucciones retiradas son la cifra estable.

## Cifras (mínimo de página / mediana / instrucciones del proceso)

| Caso | Base | Rama |
|---|---|---|
| out186 p1, todos los hilos | 71 ms, 7,145 G | 2,4 ms / 3,6 ms, 0,101 G |
| out186 p2, todos los hilos | 870 ms, 51,56 G | 9,4 ms / 11,9 ms, 0,595 G |
| out186 p1, 1 hilo | — | 6,3 ms, 0,098 G |
| out186 p2, 1 hilo | — | 43,9 ms, 0,591 G |
| out836 p1 (forma antigua) | 2,2 ms / 2,8 ms, 0,088 G | 3,0 ms / 3,2 ms, 0,098 G |
| out836 p2 (forma antigua) | 8,9 ms / 11,8 ms, 0,630 G | 9,6 ms / 12,1 ms, 0,666 G |

Con `slow-wake` (mínimo, ms, base → rama): retardo 2000 µs p1 79 → 14, p2 1358 → 19,8;
5000 µs p1 90 → 24,5, p2 1446 → 36,3. La base es de un hilo en Babel y no
sufre el retardo; la rama reparte bandas y lo paga.

## Por qué no se llega

- El coste fijo de la tubería genérica de bandas (escena, capas, composición) ronda
  41 M de instrucciones en página en blanco y ~93 M con la escena de Babel, sin pintar.
  El camino especializado antiguo se saltaba esa tubería.
- Página 2: ~327 mil píxeles hoja con 16 muestras cada uno y ~1 M de pruebas de
  uniformidad; ≈ 265 M (hojas) + ≈ 340 M (bloques) de instrucciones.

## Ideas pendientes

- Prueba de uniformidad más barata (menos esquinas, reutilizar el resultado del padre).
- Muestreo por lotes de las hojas (SIMD manual sin `unsafe` fuera de `sys.rs`).
- Saltarse la capa para escenas simples de un solo relleno.
- Menos bandas cuando el retardo de despertar domina (página 1).
