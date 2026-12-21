# Abismo 16: el abismo endurecido vuelve al camino en flujo

Base: Hilos 3 sobre `main` con Babel 10 (`43d24d2`). Máquina cargada todo el
rato (carga 8 a 40): las instrucciones y la memoria son las cifras estables.

## Qué sacaba la página del flujo

La arena endureció el abismo: las manzanas de los niveles 0 a 4 tienen los
lados como Bézier rectas y las de los niveles 0 a 2 llevan guiones, con el
trazo del nivel 0 al final. El intérprete directo lo leía todo; quien
renunciaba era `prepare_chunk`, que solo admitía trazos que fueran una rejilla
de rectángulos sin guiones. Renunciar tiraba el trabajo hecho y montaba la
escena entera: 8 regiones, 79 tareas y casi 900 MB.

## Qué cambia

- Un trazo que no es rejilla (guiones, curvas de verdad, otra matriz) se
  dibuja en su sitio del orden de pintado con el trazador general, banda a
  banda, sobre la rejilla de subpíxeles. Solo si su trazado tiene 16 384
  puntos como mucho y no quedan rectángulos ya leídos de un trazado abierto,
  que el trazador general no vería; si no, la página va por el camino general.
- El camino de escena entera (`try_prepare`, `eligible`) admite el mismo trazo,
  para que el flujo y la escena entera den los mismos bytes.
- Las Bézier rectas ya eran segmentos (`PathBuilder::curve_to`): no hizo falta
  tocar el intérprete directo.

## Cifras (`out186`, página 1 a 1000 px)

| | Base | Rama |
|---|---|---|
| Página, mínimo / mediana (turnos alternos, carga 13 a 15) | 0,63 / 0,72 s | 0,41 / 0,48 s |
| La misma, sin otros agentes en la máquina (14 turnos) | 0,42 / 0,44 s | 0,27 / 0,28 s |
| «Gigante» de interactividad, alternado (15 rondas) | 386 / 474 ms | 242 / 306 ms |
| Instrucciones | 46,6 G | 29,9 G |
| Memoria máxima | 856 MB | 165 MB |
| `diag`: regiones / tareas | 8 / 79 | 0 / 0 |
| Con un hilo, mínimo / mediana | 2,02 / 2,32 s | 1,38 / 1,63 s |

Con `slow-wake` (7 turnos, mínimo / mediana, sin otros agentes): sin retraso,
515 / 619 → 384 / 428 ms; a 2 ms, 636 / 688 → 451 / 498 ms; a 5 ms, 1 062 /
1 137 → 805 / 847 ms. El flujo sigue pagando el retraso (el doble a 5 ms):
son los relevos entre hilos que quedan. Sin cuelgues en 96 ejecuciones con 0,
2 y 5 ms (abismo de las dos semillas, gigapixel y malla).

Con la semilla anterior (`out836`) el dibujo es byte a byte el mismo y el
tiempo no cambia. Las otras 14 sesiones salen byte a byte iguales, con todos
los hilos y con uno. Con piezas lisas debajo y encima, el abismo sigue en
flujo (×0,94 a ×1,12) y fuera de las piezas no cambia nada.

## El dibujo cambia, hacia el exacto

En `out186` cambian 792 260 píxeles (media 1,45, p99 9, máximo 35). No es un
error del trazo: la base, al salirse del flujo, dibujaba la página entera con
la cobertura por píxel, y ahora sale por la rejilla de subpíxeles de 4 × 4,
la misma de `out836`, que no mezcla las figuras vecinas con el fondo.

Contra el modo exacto (64 muestras por píxel; para quitar su ruido se comparan
medias por bloques):

| | Color medio | Diferencia con signo | Bloques de 8 px | Bloques de 32 px |
|---|---|---|---|---|
| Exacto | 206,3 201,8 191,3 | | | |
| Base | 207,5 203,3 192,9 | +1,41 | 1,60 | 1,42 |
| Rama | 207,1 202,7 192,2 | +0,82 | 1,07 | 0,85 |

El testigo de la arena (los guiones del nivel 0) pasa.

## Dónde se va el tiempo ahora

CPU sumada entre hilos (`stream_bench`, mínimo de 9), con 10 hilos: inflar
105 ms, interpretar 667 ms, preparar 120 ms, dibujar 570 ms; pared, 459 ms.
Inflar corre en un solo hilo productor y la entrega en orden añade `preparar`:
la pared no baja de ahí aunque la CPU sume 1,5 s.

## Límites conocidos

- Un trazo que no es rejilla con más de 16 384 puntos saca la página al
  camino general.
- Cada banda que toca un trazo general lo recorre entero: muchas polilíneas
  altas cuestan bandas × puntos.
- Ancho de trazo cero, guiones todos nulos o más guiones que el tope siguen
  dando error, igual que en el camino por bandas.
