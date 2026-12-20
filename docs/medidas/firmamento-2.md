# Firmamento 2: de 54 a 14 ms (objetivo no alcanzado)

Escena: Mandelbrot de 10.000 iteraciones desenrolladas con trampas desde la
iteración 400, encuadrado en el cardioide. Rival aceptado más rápido: 144 ms,
así que el objetivo era 14,4 ms.

## Cifras (máquina cargada, load 4–15; se fía el mínimo)

| | antes | después |
|---|---|---|
| `pagina`, mínimo, turnos alternos (`review.sh`) | 69 ms | 41 ms |
| instrucciones por repetición | 6,79 G | 3,88 G |
| `dibujar`, 1 hilo, mínimo | 376–465 ms | 192 ms |
| `dibujar`, 10 hilos, mínimo | 69,6 ms | 51 ms |

Fases del banco (`examples/firmamento_bench.rs`): abrir 0,07 ms, escena 1 ms,
preparar 0,2 ms, ppm 0,5 ms. Todo el tiempo está en `dibujar`. Limita el cálculo
(bucle de la trampa y certificados), no la memoria ni el arranque de hilos: con
1 hilo 376 ms frente a ~54 ms con 10 es un 7× de eficiencia paralela.

## Qué se hizo

- Bloques vectorizados de 32 pasos por carril, con selección por bits (autovectoriza en NEON sin `unsafe`) y comparación de ciclo de Brent solo al final de bloque.
- Prefiltro barato de la trampa: solo se llama a `sin` exacto en los carriles sospechosos.
- Certificado de ciclo atractor (`trap_cycle.rs`): el estado final no se ve, así que una órbita que entra en un disco invariante de un ciclo de periodo ≤ 8 se concluye sin más pasos, con radios encadenados y cotas de Taylor del seno (con la paridad de signo `(-1)^k` de la reducción).
- Salto de contracción en el tramo puro: si la órbita entra en el disco, se saltan los 400 pasos puros.
- El render es idéntico byte a byte al anterior, con 1 hilo y con todos.

## Dónde va el tiempo ahora

Pasos restantes: ~42 M puros y ~7 M atrapados (antes 108 M). El certificado
(`build`, `classify`, `certify`) es ~35 % del tiempo; `block` con trampa y
`eval_chunk` siguen detrás. Lo que queda son puntos cerca de la frontera del
cardioide (multiplicador ≈ 1), bulbos de periodo ≥ 2 y la columna de la cúspide.

## Qué haría después

- Abaratar el certificado: reutilizar el disco entre píxeles vecinos (c cambia poco) en vez de reconstruirlo por punto.
- Saltos equivalentes al de contracción para periodo q ≥ 2 en el tramo puro.
- Seno vectorizado con margen y reserva exacta en el bloque atrapado.
- Probar `ANGLE_SPAN` de 0,2: bajó las instrucciones del certificado pero subió los pasos (peor en total); un radio en dos etapas tampoco ayudó.
